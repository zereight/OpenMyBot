/// What an `openmausbot:` address asks of the page. Opening one never sends, interrupts or creates anything.
#[derive(Debug, PartialEq)]
pub enum Link {
    /// A chat, or a saved app, that the page checks against what it has.
    Chat(String),
    /// A package on GitHub, offered for install.
    Package(String),
}

const MOST_BYTES: usize = 1024;
const PACKAGE_HOSTS: [&str; 3] = ["github.com", "www.github.com", "raw.githubusercontent.com"];

pub fn read(address: &str) -> Option<Link> {
    let address = address.trim();
    if address.len() > MOST_BYTES {
        return None;
    }
    let lower = address.to_ascii_lowercase();
    if ["thread/", "bot/", "app/"]
        .iter()
        .any(|kind| lower.starts_with(&format!("openmausbot://{kind}")))
    {
        return Some(Link::Chat(address.to_owned()));
    }
    let link = url::Url::parse(address).ok()?;
    if link.scheme() != "openmausbot" || link.host_str() != Some("install") {
        return None;
    }
    let (_, package) = link.query_pairs().find(|(name, _)| name == "url")?;
    let package = url::Url::parse(&package).ok()?;
    let sound = package.scheme() == "https"
        && package.username().is_empty()
        && package.password().is_none()
        && package.port().is_none()
        && package
            .host_str()
            .is_some_and(|host| PACKAGE_HOSTS.contains(&host))
        && [".md", ".json"]
            .iter()
            .any(|end| package.path().ends_with(end));
    sound.then(|| Link::Package(package.into()))
}

#[cfg(test)]
mod tests {
    use super::{Link, read};

    #[test]
    fn reads_chats_and_github_packages_and_nothing_else() {
        assert_eq!(
            read(" openmausbot://thread/t?bot=b "),
            Some(Link::Chat("openmausbot://thread/t?bot=b".into()))
        );
        assert_eq!(
            read("openmausbot://install?url=https%3A%2F%2Fgithub.com%2Fa%2Fb%2FSKILL.md"),
            Some(Link::Package("https://github.com/a/b/SKILL.md".into()))
        );
        for odd in [
            "https://github.com",
            "openmausbot://cloud",
            "openmausbot://install",
            "openmausbot://install?url=http://github.com/a.md",
            "openmausbot://install?url=https://evil.test/a.md",
            "openmausbot://install?url=https://u@github.com/a.md",
            "openmausbot://install?url=https://github.com/a.sh",
            &format!("openmausbot://bot/{}", "b".repeat(1024)),
        ] {
            assert_eq!(read(odd), None, "{odd}");
        }
    }
}
