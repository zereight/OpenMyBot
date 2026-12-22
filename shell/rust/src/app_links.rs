/// What an `openmausbot:` address asks of the page. Opening one never sends, interrupts or creates anything.
#[derive(Debug, PartialEq)]
pub enum Link {
    /// A chat, or a saved app, that the page checks against what it has.
    Chat(String),
    /// A saved app in a window of its own, as its launcher asks.
    AppWindow(String),
    /// A package on GitHub, offered for install.
    Package(String),
}

const MOST_BYTES: usize = 1024;
const PACKAGE_HOSTS: [&str; 3] = ["github.com", "www.github.com", "raw.githubusercontent.com"];

const APP: &str = "openmausbot://app/";

/// A saved app's id: it reaches a file name and a launcher's script, so nothing else passes.
pub fn is_app_id(id: &str) -> bool {
    id.strip_prefix("la_").is_some_and(|rest| {
        rest.len() == 16
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

pub fn read(address: &str) -> Option<Link> {
    let address = address.trim();
    if address.len() > MOST_BYTES {
        return None;
    }
    let lower = address.to_ascii_lowercase();
    if let Some(id) = address
        .get(APP.len()..)
        .filter(|_| lower.starts_with(APP))
        .and_then(|rest| rest.strip_suffix("?window=1"))
    {
        let id = id.strip_suffix('/').unwrap_or(id);
        return is_app_id(id).then(|| Link::AppWindow(id.to_owned()));
    }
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
        assert_eq!(
            read("openmausbot://app/la_abcdefgh12345678?window=1"),
            Some(Link::AppWindow("la_abcdefgh12345678".into()))
        );
        assert!(matches!(
            read("openmausbot://app/la_abcdefgh12345678"),
            Some(Link::Chat(_))
        ));
        for odd in [
            "openmausbot://app/../x?window=1",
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
