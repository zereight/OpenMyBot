//! A bot's skills and the shared library as the owner sees and switches them (server/routes/bot-skills.ts,
//! server/skill-library.ts, server/native-skill-choices.ts and server/drivers/pi-skills.ts). Security: a skill is
//! switched on only while its files are the ones that came in, and nothing is read or removed through a link.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;
use serde_json::{Map, Value, json};

use crate::engine::{digest, private_dir};
use crate::messages::Error;
use crate::pi_app;
use crate::reply::{self, Reply};
use crate::routes::{Refused, Server, missing};
use crate::skills::{
    SKILL_FILE_MAX, description_of, for_the_model_alone, hidden, is_folder, is_hash, is_name,
    json as file, name_of, plain_file, references_digest, text_of,
};
use crate::stored;
use crate::team::Departments;

const DESCRIPTION_MAX: usize = 1024;
const CHANGED: &str = "stored skill files changed after review — enablement is blocked";
const NO_LIBRARY: &str = "skills library is not enabled";

pub enum Edit {
    Switch(String),
    Remove(String),
    Assign,
    Unassign(String),
}

/// One change of the skill files at a time.
pub static CHANGING: Mutex<()> = Mutex::new(());

pub type Entries = BTreeMap<String, Value>;

fn wrong(why: &str) -> Refused {
    Refused::Asked(StatusCode::BAD_REQUEST, why.into())
}

fn text<'a>(entry: &'a Value, name: &str) -> &'a str {
    entry[name].as_str().unwrap_or_default()
}

fn picked(entry: &Value, names: &[&str]) -> Map<String, Value> {
    let kept = names.iter().filter(|name| !entry[**name].is_null());
    kept.map(|name| ((*name).to_owned(), entry[*name].clone()))
        .collect()
}

/// SKILL.md of a stored skill, when all of it is as it came in.
fn intact(folder: &Path, entry: &Value) -> Option<String> {
    let files = entry["files"].as_array().into_iter().flatten();
    let files: Vec<String> = files.filter_map(Value::as_str).map(str::to_owned).collect();
    let whole = entry["filesSha256"].as_str();
    let text = crate::skills::intact(folder, text(entry, "sha256"), &files, whole)?;
    let references = entry["referencesSha256"].as_str();
    let same = references.is_none() || references_digest(folder).as_deref() == references;
    same.then_some(text)
}

fn warned(entry: &Value, whole: bool) -> Value {
    let mut warnings = entry["warnings"].as_array().cloned().unwrap_or_default();
    if !whole {
        warnings.push(CHANGED.into());
    }
    warnings.into()
}

/// The bot's own skills as kept, or `None` while only a folder the bot itself writes to lists them.
fn own(data: &Path, bot: &str) -> Option<Entries> {
    let kept = data.join("skill-state").join(bot).join("skills.json");
    if !kept.exists() {
        let old = data.join("workspaces").join(bot).join("skills/skills.json");
        return (!old.exists()).then(Entries::new);
    }
    let mut entries: Entries = file(&kept).unwrap_or_default();
    entries.retain(|name, _| is_name(name));
    Some(entries)
}

pub(crate) fn own_folder(data: &Path, bot: &str, name: &str, entry: &Value) -> Option<PathBuf> {
    let root = data.join("workspaces").join(bot).join("skills");
    if !is_folder(&root) {
        return None;
    }
    let revisions = root.join(".revisions");
    match entry["storageRevision"].as_str() {
        None => Some(root.join(name)),
        Some(revision) if is_hash(revision) && is_folder(&revisions) => {
            Some(revisions.join(revision))
        }
        Some(_) => None,
    }
}

pub(crate) fn own_text(data: &Path, bot: &str, name: &str, entry: &Value) -> Option<String> {
    intact(&own_folder(data, bot, name, entry)?, entry)
}

fn own_listing(data: &Path, bot: &str, name: &str, entry: &Value) -> Value {
    let whole = own_text(data, bot, name, entry);
    let mut shown = picked(
        entry,
        &[
            "description",
            "source",
            "sha256",
            "importedAt",
            "license",
            "compatibility",
            "skippedFiles",
            "referencesSha256",
            "files",
            "filesSha256",
            "github",
        ],
    );
    shown.insert("name".into(), name.into());
    let on = entry["enabled"] == true && whole.is_some();
    shown.insert("enabled".into(), on.into());
    let learned = text(entry, "source").starts_with("learn:");
    let learned = learned && !text(entry, "appliedStageId").is_empty();
    shown.insert("editable".into(), learned.into());
    shown.insert("warnings".into(), warned(entry, whole.is_some()));
    if whole.is_some_and(|text| hidden(&text)) {
        shown.insert("disableModelInvocation".into(), true.into());
    }
    shown.into()
}

pub struct Library {
    root: PathBuf,
    entries: Entries,
}

impl Library {
    /// The library with nothing in it while a rename in it is half done, as on the Node server.
    fn read(data: &Path) -> Result<Self, String> {
        let root = data.join("skills-library");
        if fs::symlink_metadata(root.join("rename-recovery/intent.json")).is_ok() {
            return Err("skill rename recovery is unresolved".into());
        }
        let index = root.join("index.json");
        let entries = match file(&index) {
            Some(entries) => entries,
            None if index.exists() => return Err("the skills library index is invalid".into()),
            None => Entries::new(),
        };
        Ok(Self { root, entries })
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.root.join("skills").join(name)
    }

    fn text(&self, name: &str) -> Option<String> {
        let entry = self.entries.get(name).filter(|_| is_name(name))?;
        intact(&self.folder(name), entry)
    }

    fn listing(&self, name: &str, entry: &Value) -> Map<String, Value> {
        let whole = intact(&self.folder(name), entry);
        let mut shown = picked(
            entry,
            &[
                "name",
                "description",
                "source",
                "sha256",
                "importedAt",
                "license",
                "compatibility",
                "skippedFiles",
                "files",
                "github",
            ],
        );
        let on = entry["reviewState"] == "approved" && whole.is_some();
        shown.insert("enabled".into(), on.into());
        let every = entry["everyBot"] == true;
        shown.insert("everyBot".into(), every.into());
        shown.insert("editable".into(), false.into());
        let tags = entry["tags"].as_array().cloned().unwrap_or_default();
        shown.insert("tags".into(), tags.into());
        shown.insert("warnings".into(), warned(entry, whole.is_some()));
        if whole.is_some_and(|text| hidden(&text)) {
            shown.insert("disableModelInvocation".into(), true.into());
        }
        shown
    }

    fn save(&self, data: &Path) -> Result<(), Refused> {
        write(data, "skills-library", "index.json", &self.entries)
    }
}

fn write(
    data: &Path,
    folder: &str,
    name: &str,
    what: &impl serde::Serialize,
) -> Result<(), Refused> {
    private_dir(&data.join(folder)).map_err(Error::File)?;
    let text = serde_json::to_string_pretty(what).map_err(Error::from)?;
    stored::write(data, &format!("{folder}/{name}"), &format!("{text}\n"))?;
    Ok(())
}

fn left(data: &Path, bot: &str) -> HashSet<String> {
    let kept = data
        .join("skill-state")
        .join(bot)
        .join("library-opt-out.json");
    file(&kept).unwrap_or_default()
}

/// Keeps whether the bot left a skill it has through its department or as every bot does.
fn leave(data: &Path, bot: &str, names: &[&str], leaves: bool) -> Result<(), Refused> {
    let before = left(data, bot);
    let mut after = before.clone();
    for name in names {
        if leaves {
            after.insert((*name).to_owned());
        } else {
            after.remove(*name);
        }
    }
    if after == before {
        return Ok(());
    }
    let mut after: Vec<String> = after.into_iter().collect();
    after.sort();
    let folder = format!("skill-state/{bot}");
    write(data, &folder, "library-opt-out.json", &after)
}

/// Why each bot has a library skill (`libraryGrantFor`).
struct Grants {
    given: HashMap<String, Vec<String>>,
    departments: Departments,
}

impl Grants {
    fn read(data: &Path) -> Self {
        let given: HashMap<String, Vec<String>> =
            file(&data.join("skills-library/department-skills.json")).unwrap_or_default();
        let sound = given.values().flatten().all(|name| is_name(name));
        Self {
            given: if sound { given } else { HashMap::new() },
            departments: Departments::read(data).unwrap_or_default(),
        }
    }

    fn passes(&self, section: &str, skill: &str) -> bool {
        let key = self.departments.key(section.trim());
        let given = key.and_then(|key| self.given.get(key));
        given.is_some_and(|given| given.iter().any(|one| one == skill))
    }

    fn of(
        &self,
        bot: &Value,
        left: &HashSet<String>,
        name: &str,
        entry: &Value,
    ) -> Option<&'static str> {
        let mut assigned = bot["assignedSkills"].as_array().into_iter().flatten();
        if assigned.any(|one| *one == *name) {
            Some("assigned")
        } else if left.contains(name) {
            None
        } else if entry["everyBot"] == true {
            Some("everyBot")
        } else {
            let passed = self.passes(text(bot, "section"), name);
            passed.then_some("department")
        }
    }
}

/// The person's own skills Pi would load by itself that this bot does not use (`deniedNativeSkills`).
fn switched_off(data: &Path, bot: &str) -> HashSet<String> {
    let state = data.join("skill-state").join(bot);
    let mut off = HashSet::new();
    for (name, list) in [
        ("native-skills.json", "off"),
        ("imported-skills.json", "off"),
        ("imported-skills-removed.json", "removed"),
    ] {
        let kept: Value = file(&state.join(name)).unwrap_or_default();
        let names = kept[list].as_array().into_iter().flatten();
        off.extend(names.filter_map(Value::as_str).map(str::to_owned));
    }
    off
}

fn names_in(folder: &Path) -> Vec<String> {
    let found = fs::read_dir(folder).into_iter().flatten().flatten();
    let names = found.filter_map(|entry| entry.file_name().into_string().ok());
    let mut names: Vec<String> = names.filter(|name| is_name(name)).collect();
    names.sort();
    names
}

fn plain_text(file: &Path) -> Option<String> {
    let (bytes, _) = plain_file(file, SKILL_FILE_MAX)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(text).filter(|text| !text.is_empty())
}

/// What keeps the skills off that are switched off for the bot. Pi has no switch for one skill: it gets none by itself,
/// and each other one by its folder. A link an earlier turn left to a skill of the bot's own counts among them.
pub fn pi_arguments(
    data: &Path,
    bot: &str,
    agent: Option<&Path>,
    home: Option<&Path>,
) -> Vec<String> {
    let off = switched_off(data, bot);
    let own = own(data, bot).unwrap_or_default();
    let mut own_off = own.values().any(|entry| entry["enabled"] != true);
    let agent = agent.map(|agent| agent.join("skills"));
    let person = home.map(|home| home.join(".agents/skills"));
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for root in agent.into_iter().chain(person) {
        for name in names_in(&root) {
            let folder = root.join(&name);
            if plain_text(&folder.join("SKILL.md")).is_none() || !seen.insert(name.clone()) {
                continue;
            }
            if off.contains(&name) {
                own_off = true;
            } else {
                kept.extend(["--skill".into(), folder.to_string_lossy().into_owned()]);
            }
        }
    }
    if !own_off {
        return Vec::new();
    }
    kept.insert(0, "--no-skills".into());
    kept
}

pub fn is_off(data: &Path, bot: &str, name: &str) -> bool {
    switched_off(data, bot).contains(name)
}

pub struct Page {
    pub data: PathBuf,
    pub bot: String,
    pub record: Value,
    /// Set where the app shares skills through its library.
    pub library: Option<Library>,
    pub home: Option<PathBuf>,
}

impl Page {
    fn granted(&self) -> Vec<(String, &'static str)> {
        let (Some(library), own) = (&self.library, own(&self.data, &self.bot)) else {
            return Vec::new();
        };
        let own = own.unwrap_or_default();
        let (grants, left) = (Grants::read(&self.data), left(&self.data, &self.bot));
        let entries = library.entries.iter();
        let entries = entries.filter(|(name, _)| !own.contains_key(*name));
        entries
            .filter_map(|(name, entry)| {
                Some((name.clone(), grants.of(&self.record, &left, name, entry)?))
            })
            .collect()
    }

    /// The person's own skills in `~/.agents/skills`, which Pi loads by itself, except of a name the bot already has.
    fn natives(&self) -> Vec<(String, PathBuf, String)> {
        let Some(root) = self.home.as_ref().map(|home| home.join(".agents/skills")) else {
            return Vec::new();
        };
        let own = own(&self.data, &self.bot).unwrap_or_default();
        let granted: HashSet<String> = self.granted().into_iter().map(|(name, _)| name).collect();
        let names = names_in(&root).into_iter();
        names
            .filter(|name| !own.contains_key(name) && !granted.contains(name))
            .filter_map(|name| {
                let text = plain_text(&root.join(&name).join("SKILL.md"))?;
                (!for_the_model_alone(&text)).then(|| (name, root.clone(), text))
            })
            .collect()
    }

    fn native(&self, name: &str, root: &Path, said: &str) -> Value {
        let about = description_of(said).filter(|about| !about.is_empty());
        let about = about.unwrap_or_else(|| text_of(said));
        let mut shown = json!({
            "name": name, "description": omb_gate::json::cut_at(&about, DESCRIPTION_MAX),
            "enabled": !is_off(&self.data, &self.bot, name), "editable": false,
            "source": root.to_string_lossy(), "sha256": digest(said), "importedAt": "", "warnings": [],
            "skippedFiles": [], "origin": "native",
        });
        if hidden(said) {
            shown["disableModelInvocation"] = true.into();
        }
        shown
    }

    /// What bots proposed and nobody has decided on.
    fn staged(&self) -> Vec<Value> {
        let state = self.data.join("skill-state").join(&self.bot);
        let kept: Value = file(&state.join("staged.json")).unwrap_or_default();
        let own = own(&self.data, &self.bot).unwrap_or_default();
        let writes = kept["writes"].as_object().into_iter().flatten();
        let mut staged: Vec<Value> = writes
            .filter(|(_, write)| {
                let applied = own.get(text(write, "name"));
                applied.is_none_or(|entry| entry["appliedStageId"] != write["id"])
            })
            .map(|(_, write)| {
                let mut shown = write.clone();
                if let Some(shown) = shown.as_object_mut() {
                    for name in ["files", "baseSha256", "baseAppliedStageId"] {
                        shown.shift_remove(name);
                    }
                }
                shown
            })
            .collect();
        staged.sort_by(|a, b| text(a, "createdAt").cmp(text(b, "createdAt")));
        staged
    }

    pub(crate) fn view(&self) -> Value {
        let own = own(&self.data, &self.bot).unwrap_or_default();
        let mut skills: Vec<Value> = Vec::new();
        for (name, entry) in &own {
            let mut shown = own_listing(&self.data, &self.bot, name, entry);
            if self.library.is_some() {
                shown["origin"] = "private".into();
            }
            skills.push(shown);
        }
        let granted: HashMap<String, &str> = self.granted().into_iter().collect();
        let mut pool = Vec::new();
        for (name, entry) in self.library.iter().flat_map(|library| &library.entries) {
            let library = self.library.as_ref().expect("its entries were just read");
            let mut shown = library.listing(name, entry);
            match granted.get(name) {
                Some(via) => {
                    shown.insert("origin".into(), "library".into());
                    shown.insert("via".into(), (*via).into());
                    skills.push(shown.into());
                }
                None if own.contains_key(name) => {}
                None => pool.push(shown),
            }
        }
        let natives = self.natives();
        skills.extend(
            natives
                .iter()
                .map(|(name, root, said)| self.native(name, root, said)),
        );
        let mut view = json!({ "skills": skills, "staged": self.staged() });
        if self.library.is_some() {
            view["library"] = json!(pool);
            if self.record["assignedSkills"].is_array() {
                view["assignedSkills"] = self.record["assignedSkills"].clone();
            }
        }
        view
    }

    fn text(&self, name: &str) -> Option<String> {
        if let Some(entry) = own(&self.data, &self.bot).unwrap_or_default().get(name) {
            return own_text(&self.data, &self.bot, name, entry);
        }
        if self.granted().iter().any(|(granted, _)| granted == name) {
            return self.library.as_ref()?.text(name);
        }
        let mut natives = self.natives().into_iter();
        natives
            .find(|(native, ..)| native == name)
            .map(|(.., said)| said)
    }

    pub(crate) fn save_own(&self, entries: &Entries) -> Result<(), Refused> {
        let folder = format!("skill-state/{}", self.bot);
        write(&self.data, &folder, "skills.json", entries)
    }

    pub(crate) fn own(&self) -> Result<Entries, Refused> {
        let why = "this bot's skills are from before the app kept them itself; open them once with the Node server";
        let old = || Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into());
        own(&self.data, &self.bot).ok_or_else(old)
    }

    pub(crate) fn switch(&self, name: &str, on: bool) -> Result<Reply, Refused> {
        let mut own = self.own()?;
        if let Some(entry) = own.get_mut(name) {
            if on && own_text(&self.data, &self.bot, name, entry).is_none() {
                return Err(missing(
                    "stored skill files changed after review — remove and import or learn it again",
                ));
            }
            entry["enabled"] = on.into();
            let shown = own_listing(&self.data, &self.bot, name, entry);
            self.save_own(&own)?;
            return Ok(reply::json(StatusCode::OK, &json!({ "skill": shown })));
        }
        let natives = self.natives();
        let Some((_, root, said)) = natives.iter().find(|(native, ..)| native == name) else {
            return Err(missing(&format!("no imported skill named \"{name}\"")));
        };
        for (kept, list) in [
            ("native-skills.json", "off"),
            ("imported-skills.json", "off"),
            ("imported-skills-removed.json", "removed"),
        ] {
            let path = self.data.join("skill-state").join(&self.bot).join(kept);
            let before: Value = file(&path).unwrap_or_else(|| json!({}));
            let names = before[list].as_array().into_iter().flatten();
            let mut names: Vec<&str> = names.filter_map(Value::as_str).collect();
            let had = names.contains(&name);
            names.retain(|one| *one != name);
            if !on && kept == "native-skills.json" {
                names.push(name);
            } else if !on || !had {
                continue;
            }
            names.sort_unstable();
            let mut after = before.clone();
            after[list] = json!(names);
            let folder = format!("skill-state/{}", self.bot);
            write(&self.data, &folder, kept, &after)?;
        }
        let shown = self.native(name, root, said);
        Ok(reply::json(StatusCode::OK, &json!({ "skill": shown })))
    }

    pub(crate) fn remove_own(&self, mut own: Entries, name: &str) -> Result<(), Refused> {
        let root = self.data.join("workspaces").join(&self.bot).join("skills");
        if fs::symlink_metadata(&root).is_ok_and(|found| !found.is_dir()) {
            let why =
                "the workspace skills path is a symlink or file; refusing to remove through it";
            return Err(Refused::Asked(StatusCode::CONFLICT, why.into()));
        }
        let entry = own.remove(name).expect("the caller found the skill");
        let folder = own_folder(&self.data, &self.bot, name, &entry);
        let revised = entry["storageRevision"].is_string();
        let folder = folder.filter(|folder| !revised || intact(folder, &entry).is_some());
        self.save_own(&own)?;
        let revisions = root.join(".revisions");
        let earlier = fs::read_dir(&revisions).into_iter().flatten().flatten();
        let earlier = earlier.map(|entry| entry.path()).filter(|path| {
            let hashed = path.file_name().and_then(|name| name.to_str());
            let said = plain_text(&path.join("SKILL.md"));
            hashed.is_some_and(is_hash)
                && is_folder(path)
                && said.and_then(|said| name_of(&said)).as_deref() == Some(name)
        });
        let earlier = earlier.filter(|_| is_folder(&revisions));
        for folder in folder.into_iter().chain(earlier) {
            if is_folder(&folder)
                && let Err(error) = fs::remove_dir_all(&folder)
            {
                eprintln!("omb-server: {} was not removed: {error}", folder.display());
            }
        }
        Ok(())
    }
}

impl Server {
    pub(crate) fn skills_page(&self, id: &str) -> Result<Page, Refused> {
        let record = {
            let roster = self.roster();
            let bot = roster.bot(id).ok_or_else(|| missing("no such bot"))?;
            bot.record()?
        };
        let failed = |why| Refused::Asked(StatusCode::INTERNAL_SERVER_ERROR, why);
        let config = pi_app::config_file(&self.data).map_err(failed)?;
        let instance = record["modelSelection"]["instanceId"].as_str();
        let set = &config["instances"][instance.unwrap_or_default()]["environment"]["HOME"];
        let home = set.as_str().map(PathBuf::from);
        let library = (config["features"]["skillsLibrary"] == true).then(|| {
            Library::read(&self.data).unwrap_or_else(|why| {
                eprintln!("omb-server: the skills library: {why}");
                Library {
                    root: self.data.join("skills-library"),
                    entries: Entries::new(),
                }
            })
        });
        Ok(Page {
            data: self.data.clone(),
            bot: id.to_owned(),
            record,
            library,
            home: home.or_else(|| std::env::var_os("HOME").map(PathBuf::from)),
        })
    }

    pub(crate) fn bot_skills(&self, id: &str) -> Result<Reply, Refused> {
        Ok(reply::json(StatusCode::OK, &self.skills_page(id)?.view()))
    }

    pub(crate) fn bot_skill(&self, id: &str, name: &str) -> Result<Reply, Refused> {
        let said = self.skills_page(id)?.text(name);
        let said = said.ok_or_else(|| missing("no such skill"))?;
        Ok(reply::json(StatusCode::OK, &json!({ "text": said })))
    }

    fn shared_library(&self) -> Result<Library, Refused> {
        let failed = |why| Refused::Asked(StatusCode::INTERNAL_SERVER_ERROR, why);
        let config = pi_app::config_file(&self.data).map_err(failed)?;
        if config["features"]["skillsLibrary"] != true {
            return Err(missing(NO_LIBRARY));
        }
        Library::read(&self.data).map_err(|why| Refused::Asked(StatusCode::NOT_FOUND, why))
    }

    pub(crate) fn library(&self) -> Result<Reply, Refused> {
        let library = self.shared_library()?;
        let grants = Grants::read(&self.data);
        let usage: Value = file(&library.root.join("usage.json")).unwrap_or_default();
        let (bots, sections) = {
            let roster = self.roster();
            let bots = roster.bots.iter().map(|bot| {
                let record = bot.record()?;
                let left = left(&self.data, bot.id());
                Ok((bot.id().to_owned(), bot.name(), record, left))
            });
            (
                bots.collect::<Result<Vec<_>, Error>>()?,
                roster.sections.clone(),
            )
        };
        let skills = library.entries.iter().map(|(name, entry)| {
            let mut shown = library.listing(name, entry);
            for name in [
                "editable",
                "sha256",
                "skippedFiles",
                "files",
                "github",
                "disableModelInvocation",
            ] {
                shown.shift_remove(name);
            }
            let sections = sections
                .iter()
                .filter(|section| grants.passes(section, name));
            shown.insert("departments".into(), json!(sections.collect::<Vec<_>>()));
            shown.insert("version".into(), entry["package"]["release"].clone());
            let having = bots.iter();
            let having =
                having.filter(|(_, _, bot, left)| grants.of(bot, left, name, entry).is_some());
            let having = having.map(|(id, name, ..)| json!({ "id": id, "name": name }));
            shown.insert("assignedBots".into(), having.collect());
            if let Some(used) = usage["skills"].get(name) {
                shown.insert("usage".into(), used.clone());
            }
            shown
        });
        let body = json!({ "skills": skills.collect::<Vec<_>>() });
        Ok(reply::json(StatusCode::OK, &body))
    }

    pub(crate) fn library_skill(&self, name: &str) -> Result<Reply, Refused> {
        let said = self.shared_library()?.text(name);
        let said = said.ok_or_else(|| missing("no such skill"))?;
        Ok(reply::json(StatusCode::OK, &json!({ "text": said })))
    }

    /// Switches a library skill on or off for all who have it, or gives it to every bot.
    pub(crate) fn edit_library(&self, name: &str, body: &Value) -> Result<Reply, Refused> {
        let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut library = self.shared_library()?;
        let asked = body.as_object().filter(|asked| asked.len() == 1);
        let asked = asked.and_then(|asked| asked.iter().next());
        let (what, on) = match asked {
            Some((what, Value::Bool(on))) if ["enabled", "everyBot"].contains(&&**what) => {
                (what, *on)
            }
            Some((what, _)) if ["departments", "rename"].contains(&&**what) => {
                let why = format!("changing a library skill's {what} is not ported to omb-server");
                return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why));
            }
            _ => {
                return Err(wrong(
                    "send exactly one of enabled, everyBot, departments or rename",
                ));
            }
        };
        let absent = || missing(&format!("no library skill named \"{name}\""));
        let whole = library.text(name).is_some();
        let entry = library.entries.get_mut(name).ok_or_else(absent)?;
        if what == "enabled" {
            if on && !whole {
                return Err(missing(
                    "stored skill files changed after review — the library entry cannot be approved",
                ));
            }
            entry["reviewState"] = if on { "approved" } else { "disabled" }.into();
        } else if on {
            entry["everyBot"] = true.into();
        } else if let Some(entry) = entry.as_object_mut() {
            entry.shift_remove("everyBot");
        }
        library.save(&self.data)?;
        let shown = library.listing(name, &library.entries[name]);
        Ok(reply::json(StatusCode::OK, &json!({ "skill": shown })))
    }

    /// Changes which library skills are the bot's own to use.
    fn assign(&self, id: &str, names: &[&str]) -> Result<(), Refused> {
        let mut roster = self.held_roster();
        roster.bot(id).ok_or_else(|| missing("no such bot"))?;
        let patch = vec![("assignedSkills", Some(json!(names)))];
        roster.edit_bot(&self.data, id, &patch, None)?;
        let bot = roster.bot(id).expect("a change keeps the bot").wire(None)?;
        self.events.tell(&json!({ "kind": "bot", "bot": bot }));
        Ok(())
    }

    fn unassign(&self, page: &Page, name: &str) -> Result<bool, Refused> {
        let library = page.library.as_ref();
        let entry = library.and_then(|library| library.entries.get(name));
        let left_by = left(&page.data, &page.bot);
        let has = entry
            .and_then(|entry| Grants::read(&page.data).of(&page.record, &left_by, name, entry));
        if has.is_none() {
            return Ok(false);
        }
        leave(&page.data, &page.bot, &[name], true)?;
        let assigned = page.record["assignedSkills"]
            .as_array()
            .into_iter()
            .flatten();
        let assigned: Vec<&str> = assigned.filter_map(Value::as_str).collect();
        if assigned.contains(&name) {
            let rest: Vec<&str> = assigned.into_iter().filter(|one| *one != name).collect();
            self.assign(&page.bot, &rest)?;
        }
        Ok(true)
    }

    pub(crate) fn edit_skills(
        &self,
        id: &str,
        edit: &Edit,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
        let page = self.skills_page(id)?;
        let done = || Ok(reply::json(StatusCode::OK, &json!({ "ok": true })));
        match edit {
            Edit::Switch(name) => {
                let on = body["enabled"].as_bool();
                page.switch(
                    name,
                    on.ok_or_else(|| wrong("enabled must be true or false"))?,
                )
            }
            Edit::Remove(name) => {
                let own = page.own()?;
                if own.contains_key(name) {
                    page.remove_own(own, name)?;
                    return done();
                }
                if self.unassign(&page, name)? {
                    return done();
                }
                let native = page.natives().iter().any(|(native, ..)| native == name);
                Err(missing(&match native {
                    true => format!(
                        "\"{name}\" comes from this bot's engine and can't be removed here."
                    ),
                    false => format!("no imported skill named \"{name}\""),
                }))
            }
            Edit::Assign => {
                let library = page.library.as_ref().ok_or_else(|| missing(NO_LIBRARY))?;
                let names = body["skills"].as_array().filter(|names| names.len() <= 200);
                let names = names.and_then(|names| {
                    let names = names.iter().map(Value::as_str);
                    let names =
                        names.map(|name| name.filter(|name| (1..=64).contains(&name.len())));
                    names.collect::<Option<Vec<&str>>>()
                });
                let asked = names.ok_or_else(|| wrong("skills must be a list of skill names"))?;
                let mut names = Vec::new();
                for name in asked {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                let unknown = names
                    .iter()
                    .filter(|name| !library.entries.contains_key(**name));
                let unknown: Vec<&str> = unknown.copied().collect();
                if !unknown.is_empty() {
                    let why = format!("not in the library: {}", unknown.join(", "));
                    return Err(Refused::Asked(StatusCode::UNPROCESSABLE_ENTITY, why));
                }
                leave(&page.data, id, &names, false)?;
                self.assign(id, &names)?;
                Ok(reply::json(
                    StatusCode::OK,
                    &json!({ "assignedSkills": names }),
                ))
            }
            Edit::Unassign(name) => {
                page.library.as_ref().ok_or_else(|| missing(NO_LIBRARY))?;
                match self.unassign(&page, name)? {
                    true => done(),
                    false => Err(missing("this bot does not have that library skill")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        let data = std::env::temp_dir().join(format!("omb-skillpage-{}", crate::engine::uuid()));
        for name in ["one", "two"] {
            let folder = data.join("home/.agents/skills").join(name);
            private_dir(&folder).unwrap();
            let said = format!("---\nname: {name}\ndescription: Does {name}\n---\nx");
            fs::write(folder.join("SKILL.md"), said).unwrap();
        }
        data
    }

    fn page(data: &Path) -> Page {
        Page {
            data: data.to_owned(),
            bot: "b".into(),
            record: json!({ "id": "b" }),
            library: None,
            home: Some(data.join("home")),
        }
    }

    #[test]
    fn a_skill_switched_off_is_kept_from_pi_and_comes_back() {
        let data = folder();
        let home = data.join("home");
        let told = || pi_arguments(&data, "b", None, Some(&home));
        assert!(told().is_empty());
        assert!(page(&data).switch("one", false).is_ok());
        let two = home
            .join(".agents/skills/two")
            .to_string_lossy()
            .into_owned();
        assert_eq!(told(), ["--no-skills", "--skill", &two]);
        assert!(page(&data).switch("one", true).is_ok());
        assert!(told().is_empty());
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_changed_skill_is_not_switched_on_and_a_link_is_not_followed_to_remove_one() {
        let data = folder();
        let kept = data.join("workspaces/b/skills/mine");
        private_dir(&kept).unwrap();
        fs::write(kept.join("SKILL.md"), "changed").unwrap();
        let entry = json!({ "mine": { "description": "d", "enabled": false, "source": "x", "sha256": digest("first") } });
        assert!(write(&data, "skill-state/b", "skills.json", &entry).is_ok());
        assert!(page(&data).switch("mine", true).is_err());
        assert!(page(&data).switch("mine", false).is_ok());
        let elsewhere = data.join("elsewhere");
        fs::rename(data.join("workspaces/b/skills"), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, data.join("workspaces/b/skills")).unwrap();
        let own = page(&data).own().ok().unwrap();
        assert!(page(&data).remove_own(own, "mine").is_err());
        assert!(elsewhere.join("mine/SKILL.md").exists());
        fs::remove_dir_all(data).unwrap();
    }
}
