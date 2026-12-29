//! What the owner entered as the enrolment code: the code, or the whole
//! command the network's page shows, in a form the manifest declares. A
//! command is only read for its code and server, never run.
//!
//! No reason here repeats the text: it holds a one-time code.

use pumas_library::plugins::connector::{EnrollCommand, Network};
use url::Url;

/// What was entered, understood but not checked with the network.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Entered {
    pub(super) code: String,
    /// It was a whole command.
    pub(super) command: bool,
    /// The server the command names, when it is not the default one.
    pub(super) server: Option<String>,
}

/// Why something cannot be used to enrol.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refused {
    pub(super) reason: String,
    /// It is about the server the owner chose, not the code.
    pub(super) chosen_server: bool,
}

/// Read `text`, with the `server` the owner chose beside it.
pub(super) fn read(
    network: &Network,
    text: &str,
    server: Option<&str>,
) -> Result<Entered, Refused> {
    let chosen = server.map(str::trim).filter(|server| !server.is_empty());
    if let Some(chosen) = chosen {
        check_server(network, chosen).map_err(|reason| Refused {
            reason,
            chosen_server: true,
        })?;
    }
    read_code(network, text, chosen).map_err(|reason| Refused {
        reason,
        chosen_server: false,
    })
}

fn read_code(network: &Network, text: &str, chosen: Option<&str>) -> Result<Entered, String> {
    let words = words(text);
    let entered = match words.as_slice() {
        [] => return Err("enter the code first".into()),
        [code] => Entered {
            code: code.clone(),
            command: false,
            server: None,
        },
        _ => command(network, &words)?,
    };
    if entered.code.starts_with('-') || entered.code.chars().any(char::is_control) {
        return Err("the code must be one word that does not start with '-'".into());
    }
    check_kind(network, &entered.code)?;
    let Some(named) = entered.server else {
        return Ok(entered);
    };
    check_server(network, &named)
        .map_err(|reason| format!("the command's server cannot be used: {reason}. {CODE_ALONE}"))?;
    if chosen.is_some_and(|chosen| !same(chosen, &named)) {
        return Err(format!(
            "the command enrols with {named}, but another server is chosen; clear one of them"
        ));
    }
    Ok(Entered {
        server: (!same(&named, &network.default_server)).then_some(named),
        ..entered
    })
}

/// What to do about a command Pumas cannot use as it is.
const CODE_ALONE: &str =
    "Paste the code alone, and enter the address of its gateway as the server unless it is the \
     default one";

/// Refuse another code of the network's, wherever it was entered.
fn check_kind(network: &Network, text: &str) -> Result<(), String> {
    let mut others = network.other_codes.iter();
    match others.find(|other| holds(text, &other.prefix)) {
        Some(other) => Err(other.reason.clone()),
        None => Ok(()),
    }
}

/// Whether `text` is a code that starts with `prefix`, or an address with
/// such a code in it, as a link to an invite has.
fn holds(text: &str, prefix: &str) -> bool {
    let text = text.replace("%3d", "=").replace("%3D", "=");
    text.match_indices(prefix).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        !before.is_some_and(char::is_alphanumeric)
    })
}

/// The rules for any server the box may enrol with. A code can end up here
/// too, so no reason repeats what was entered.
fn check_server(network: &Network, server: &str) -> Result<(), String> {
    check_kind(network, server)?;
    if !network.server_override && !same(server, &network.default_server) {
        return Err(format!(
            "{} does not allow another server than {}",
            network.display_name, network.default_server
        ));
    }
    match Url::parse(server) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => Ok(()),
        _ => Err(format!(
            "a server is an http or https address, such as {}",
            network.default_server
        )),
    }
}

fn same(one: &str, other: &str) -> bool {
    let plain = |server: &str| {
        Url::parse(server).map_or_else(|_| server.to_owned(), |url| url.as_str().to_owned())
    };
    plain(one).trim_end_matches('/') == plain(other).trim_end_matches('/')
}

/// The words as a shell or PowerShell separates them, without quotes.
fn words(text: &str) -> Vec<String> {
    text.replace('|', " | ")
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'', '`']).to_owned())
        .filter(|word| !word.is_empty())
        .collect()
}

fn command(network: &Network, words: &[String]) -> Result<Entered, String> {
    for form in &network.enroll_commands {
        let length = form.before.len();
        let at = words.windows(length).position(|window| {
            let mut pairs = window.iter().zip(&form.before);
            pairs.all(|(word, wanted)| program(word).eq_ignore_ascii_case(wanted))
        });
        if let Some(at) = at {
            return after(network, form, &words[..at], &words[at + length..]);
        }
    }
    Err(format!(
        "this is neither one code nor a command {} gives; paste the code alone, or the whole \
         command",
        network.display_name
    ))
}

/// The code and server in the words `after` the declared ones, and in the
/// variables set `before` them. A word that is neither may change where or
/// how the box enrols, so it is refused rather than left out.
fn after(
    network: &Network,
    form: &EnrollCommand,
    before: &[String],
    after: &[String],
) -> Result<Entered, String> {
    let mut server = form.server_variable.as_ref().and_then(|name| {
        let set = |word: &String| word.strip_prefix(name)?.strip_prefix('=').map(unquoted);
        before.iter().rev().find_map(set)
    });
    let mut code = None;
    let mut rest = after.iter();
    while let Some(word) = rest.next() {
        let (flag, value) = match word.split_once('=') {
            Some((flag, value)) => (flag, Some(unquoted(value))),
            None => (word.as_str(), None),
        };
        if form.server_flag.as_deref() == Some(flag) {
            let value = value.or_else(|| rest.next().cloned());
            server =
                Some(value.ok_or_else(|| format!("the command names no server after {flag}"))?);
        } else if flag.starts_with('-') {
            return Err(format!(
                "the command has {flag}, which Pumas does not use. {CODE_ALONE}"
            ));
        } else if code.is_none() {
            code = Some(word.clone());
        } else {
            return Err(format!("the command has more after its code. {CODE_ALONE}"));
        }
    }
    Ok(Entered {
        code: code.ok_or_else(|| {
            format!(
                "the command ends before its code; copy the whole command from {} again",
                network.display_name
            )
        })?,
        command: true,
        server,
    })
}

fn unquoted(value: &str) -> String {
    value.trim_matches(['"', '\'']).to_owned()
}

/// A program's name without its directory and `.exe`.
fn program(word: &str) -> &str {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(end) if cut > 0 && end.eq_ignore_ascii_case(".exe") => &name[..cut],
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumas_library::plugins::manifest::PluginManifest;

    /// Made up, in the shapes upstream's gateway makes.
    const CODE: &str = "K7QF2M9XEXAMPLE";
    const DEFAULT: &str = "https://communitytokens.org";

    fn network() -> Network {
        let shipped = include_str!("../../../../../launcher-data/plugins/community-tokens.json");
        let manifest = PluginManifest::decode("community-tokens.json", shipped).unwrap();
        manifest.as_connector().unwrap().connector.network.clone()
    }

    fn reason(network: &Network, text: &str, server: Option<&str>) -> String {
        read(network, text, server).unwrap_err().reason
    }

    fn found(command: bool, server: Option<&str>) -> Result<Entered, Refused> {
        Ok(Entered {
            code: CODE.into(),
            command,
            server: server.map(Into::into),
        })
    }

    #[test]
    fn a_code_is_taken_as_it_is_and_from_every_command_upstream_shows() {
        let network = network();
        assert_eq!(
            read(&network, &format!("  {CODE}\n"), None),
            found(false, None)
        );
        let other = "https://frankfurt.communitytokens.org";
        let agent = r#"& "$dir\ct-agent.exe" enroll"#;
        for (text, server) in [
            (
                format!("curl -fsSL {DEFAULT}/install.sh | sh -s -- {CODE}"),
                None,
            ),
            (
                format!("curl -fsSL {DEFAULT}/install.sh |sh -s -- '{CODE}'"),
                None,
            ),
            (
                format!("curl -fsSL {other}/install.sh | CT_SERVER={other} sh -s -- {CODE}"),
                Some(other),
            ),
            (
                format!(
                    "curl -fsSL {other}/install.sh | CT_SERVER=\"{other}\" /bin/sh -s -- {CODE}"
                ),
                Some(other),
            ),
            (
                format!("ct-agent.exe enroll {CODE} --server {DEFAULT}/"),
                None,
            ),
            (format!("{agent} {CODE} --server '{other}'"), Some(other)),
            (
                format!("ct-agent enroll --server={other} {CODE}"),
                Some(other),
            ),
            (
                format!("~/.communitytokens/bin/ct-agent enroll {CODE}"),
                None,
            ),
        ] {
            assert_eq!(read(&network, &text, None), found(true, server), "{text}");
        }
    }

    #[test]
    fn an_invite_code_is_named_with_where_it_goes_and_not_repeated() {
        let network = network();
        let invite = format!("cti_{}", "a2".repeat(26));
        for text in [
            invite.clone(),
            invite[..20].to_owned(),
            format!("{DEFAULT}/?ref=orange-box#invite={invite}"),
            format!("{DEFAULT}/#invite%3D{invite}"),
            format!("curl -fsSL {DEFAULT}/install.sh | sh -s -- {invite}"),
        ] {
            let reason = reason(&network, &text, None);
            assert!(reason.starts_with("This is an invite code."), "{reason}");
            assert!(!reason.contains("a2a2"), "{reason}");
        }
        // Entered as the server it is no more sent or repeated.
        for server in [invite.clone(), format!("{DEFAULT}/#invite={invite}")] {
            let refused = read(&network, CODE, Some(&server)).unwrap_err();
            assert!(refused.chosen_server);
            assert!(refused.reason.starts_with("This is an invite code."));
            let text = format!("ct-agent enroll {CODE} --server {server}");
            let refused = read(&network, &text, None).unwrap_err();
            assert!(!refused.chosen_server);
            assert!(!refused.reason.contains("a2a2"), "{}", refused.reason);
        }
        // Nor is a code of the right kind.
        let refused = read(&network, CODE, Some(CODE)).unwrap_err();
        assert!(refused.chosen_server && !refused.reason.contains(CODE));
        // Only the manifest knows the form.
        let mut plain = network;
        plain.other_codes.clear();
        assert_eq!(read(&plain, &invite, None).unwrap().code, invite);
    }

    #[test]
    fn a_command_that_would_do_something_else_is_refused_without_its_code() {
        let network = network();
        for (text, says) in [
            (format!("enrol me {CODE}"), "neither one code nor a command"),
            (format!("sh -s -- {CODE} && reboot"), "more after its code"),
            (
                format!("ct-agent enroll {CODE} --gateway frankfurt"),
                "enter the address of its gateway as the server",
            ),
            (format!("ct-agent enroll {CODE} --note={CODE}"), "--note,"),
            (
                format!("ct-agent enroll {CODE} --server"),
                "no server after --server",
            ),
            (
                format!("ct-agent enroll {CODE} --server $server"),
                "a server is an http or https address",
            ),
            (
                format!("CT_SERVER=ftp://x sh -s -- {CODE}"),
                "a server is an http or https address",
            ),
            (
                "curl -fsSL https://x/install.sh | sh -s --".into(),
                "ends before its code",
            ),
            ("".into(), "enter the code first"),
            ("--update".into(), "does not start with '-'"),
        ] {
            let reason = reason(&network, &text, None);
            assert!(reason.contains(says), "{text}: {reason}");
            assert!(!reason.contains(CODE), "{reason}");
        }
    }

    #[test]
    fn a_server_in_a_command_follows_the_rules_for_a_chosen_one() {
        let mut network = network();
        let other = "https://frankfurt.communitytokens.org";
        let text = format!("ct-agent enroll {CODE} --server {other}");
        assert_eq!(
            read(
                &network,
                &text,
                Some("https://frankfurt.communitytokens.org/")
            ),
            found(true, Some(other))
        );
        let refused = reason(&network, &text, Some("http://127.0.0.1:8080"));
        assert!(refused.contains("another server is chosen"), "{refused}");
        network.server_override = false;
        let reason = reason(&network, &text, None);
        assert!(reason.contains("does not allow another server"), "{reason}");
        assert_eq!(read(&network, CODE, None), found(false, None));
    }
}
