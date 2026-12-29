use super::*;
use crate::plugins::manifest::{
    BuildTool, InstallerStrategy, ManifestError, PluginManifest, Qualification, ReleaseSourceKind,
    SumDb, VariantOs,
};

const COMMUNITY_TOKENS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../launcher-data/plugins/community-tokens.json"
));

fn shipped() -> serde_json::Value {
    serde_json::from_str(COMMUNITY_TOKENS).unwrap()
}

fn decode(value: &serde_json::Value) -> Result<PluginManifest, ManifestError> {
    PluginManifest::decode("community-tokens.json", &value.to_string())
}

fn reasons(value: &serde_json::Value) -> String {
    decode(value).unwrap_err().reason()
}

/// Asserts that changing the shipped manifest with `edit` is refused with a
/// reason containing `expected`.
fn refused(edit: impl FnOnce(&mut serde_json::Value), expected: &str) {
    let mut value = shipped();
    edit(&mut value);
    let reason = reasons(&value);
    assert!(
        reason.contains(expected),
        "expected {expected:?} in: {reason}"
    );
}

#[test]
fn the_community_tokens_manifest_decodes_into_typed_sections() {
    let manifest = decode(&shipped()).unwrap();
    assert_eq!(manifest.kind(), PluginKind::Connector);
    assert!(manifest.as_inference_backend().is_none());
    assert!(
        manifest.plugin_config().is_none(),
        "a connector is no engine"
    );
    assert!(manifest.mode_ids().is_empty());
    assert!(!manifest.presentation().enabled_by_default);
    let connector = manifest.as_connector().unwrap();
    assert_eq!(connector.id, "community-tokens");

    let source = &connector.release.sources[0];
    assert_eq!(source.kind, ReleaseSourceKind::GitSource);
    assert_eq!(source.installer, InstallerStrategy::SourceBuild);
    assert_eq!(source.git_ref.as_deref(), Some("main"));
    let build = source.build.as_ref().unwrap();
    assert_eq!(build.tool, BuildTool::Go);
    assert_eq!(build.package, "./cmd/ct-agent");
    assert_eq!(build.sumdb, SumDb::Off);
    assert_eq!(connector.release.build_tools[0].tool, BuildTool::Go);

    let section = &connector.connector;
    assert_eq!(section.endpoints.len(), 5);
    assert_eq!(
        connector.secret("box_token").unwrap().persistence,
        SecretPersistence::Keychain
    );
    assert_eq!(section.engine_auth.secret, "engine_key");
    assert_eq!(
        section.commands.get(CommandName::Run).secrets,
        ["box_token", "engine_key"]
    );
    // Declared defaults: vouched-only on, tool calls off.
    assert!(section.controls.vouched_only.as_ref().unwrap().default);
    assert!(!section.controls.allow_tools.as_ref().unwrap().default);
    assert_eq!(section.controls.concurrency.as_ref().unwrap().max, 2);
    assert_eq!(
        section.events.map["connected"].event(),
        ConnectorEvent::Online
    );
    assert_eq!(section.stop.drain.signal, Signal::Term);
    assert_eq!(
        section.stop.drain.windows_event,
        Some(ConsoleEvent::CtrlBreak)
    );
    assert_eq!(section.stop.abort.windows_event, None);

    // GitHub releases wait, with their reason, until one is published and
    // its evidence recorded.
    let release = &connector.release.sources[1];
    assert_eq!(release.kind, ReleaseSourceKind::GithubRelease);
    assert_eq!(release.installer, InstallerStrategy::ReleaseBinary);
    assert_eq!(
        release.repo.as_deref(),
        Some("economyofwisdom/communitytokens.org")
    );
    assert_eq!(release.checksums.as_deref(), Some("SHA256SUMS"));
    for variant in connector
        .variants
        .iter()
        .filter(|variant| variant.source.as_deref() == Some(release.id.as_str()))
    {
        assert_eq!(
            variant.qualification,
            Qualification::Planned,
            "{}",
            variant.id
        );
        assert!(
            variant
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("published")),
            "{}",
            variant.id
        );
    }
    // Each platform Pumas ships for installs the network's own download by
    // default; only Linux is qualified. Building stays a choice there.
    let download = &connector.release.sources[2];
    assert_eq!(download.kind, ReleaseSourceKind::DirectDownload);
    assert_eq!(download.installer, InstallerStrategy::ReleaseBinary);
    assert_eq!(
        download.base_url.as_deref(),
        Some("https://communitytokens.org/dl/")
    );
    assert_eq!(
        download.version_header.as_deref(),
        Some("X-CT-Agent-Version")
    );
    assert_eq!(download.notices, ["LICENSE", "THIRD_PARTY_NOTICES"]);
    assert_eq!(connector.release.version_args, ["version"]);
    let chosen = |os, arch| {
        let variant = crate::plugins::manifest::variant_for(&connector.variants, os, arch).unwrap();
        (variant.id.as_str(), variant.qualification)
    };
    assert_eq!(
        chosen("linux", "x86_64"),
        ("linux-x86_64-download", Qualification::Qualified)
    );
    assert_eq!(
        chosen("macos", "aarch64"),
        ("macos-aarch64-download", Qualification::Untested)
    );
    assert_eq!(
        chosen("windows", "x86_64"),
        ("windows-x86_64-download", Qualification::Untested)
    );
    assert_eq!(
        chosen("linux", "aarch64"),
        ("linux-aarch64-release", Qualification::Planned)
    );
    let built = connector
        .variants
        .iter()
        .find(|variant| variant.id == "linux-x86_64")
        .unwrap();
    assert_eq!(built.source.as_deref(), Some("upstream-main"));
    assert_eq!(built.qualification, Qualification::Qualified);
    assert_eq!(
        connector
            .release
            .entry
            .get(&VariantOs::Windows)
            .map(String::as_str),
        Some("ct-agent.exe")
    );
}

#[test]
fn enrolment_guidance_is_optional_and_checked() {
    let manifest = decode(&shipped()).unwrap();
    let network = &manifest.as_connector().unwrap().connector.network;
    assert_eq!(
        network.enroll_url.as_deref(),
        Some("https://communitytokens.org/#share-your-computer")
    );
    assert_eq!(
        network.enroll_code_label.as_deref(),
        Some("Command or enrolment code")
    );
    assert_eq!(network.enroll_steps.as_ref().unwrap().len(), 4);

    // A network with no enrolment page, label or steps is valid.
    let mut value = shipped();
    let section = value["connector"]["network"].as_object_mut().unwrap();
    for field in [
        "enrollUrl",
        "enrollCodeLabel",
        "enrollSteps",
        "otherCodes",
        "enrollCommands",
    ] {
        section.remove(field);
    }
    let manifest = decode(&value).unwrap();
    let network = &manifest.as_connector().unwrap().connector.network;
    assert_eq!(network.enroll_url, None);
    assert_eq!(network.enroll_code_label, None);
    assert_eq!(network.enroll_steps, None);

    refused(
        |value| value["connector"]["network"]["enrollUrl"] = "http://communitytokens.org".into(),
        "connector.network.enrollUrl \"http://communitytokens.org\" must be an https URL",
    );
    refused(
        |value| value["connector"]["network"]["enrollUrl"] = "https:///enrol".into(),
        "must be an https URL",
    );
    refused(
        |value| value["connector"]["network"]["enrollCodeLabel"] = " ".into(),
        "connector.network.enrollCodeLabel \" \" must be one line of text",
    );
    refused(
        |value| value["connector"]["network"]["enrollCodeLabel"] = "Enrolment\ncode".into(),
        "must be one line of text",
    );
    refused(
        |value| value["connector"]["network"]["enrollSteps"] = serde_json::json!([]),
        "connector.network.enrollSteps must name at least one step, or be left out",
    );
    refused(
        |value| {
            value["connector"]["network"]["enrollSteps"] = serde_json::json!(["Get a code", ""])
        },
        "connector.network.enrollSteps entry \"\" must be one line of text",
    );
    refused(
        |value| value["connector"]["network"]["enrollSteps"] = serde_json::json!("Get a code"),
        "invalid type",
    );
    refused(
        |value| value["connector"]["network"]["otherCodes"][0]["prefix"] = "".into(),
        "connector.network.otherCodes prefix \"\" must be one word",
    );
    refused(
        |value| value["connector"]["network"]["otherCodes"][0]["reason"] = "".into(),
        "connector.network.otherCodes reason \"\" must be one line of text",
    );
    refused(
        |value| {
            value["connector"]["network"]["enrollCommands"][0]["before"] = serde_json::json!([])
        },
        "connector.network.enrollCommands before [] must name the words before the code",
    );
    refused(
        |value| value["connector"]["network"]["enrollCommands"][0]["serverVariable"] = "A=".into(),
        "connector.network.enrollCommands serverVariable \"A=\" must be one name",
    );
}

#[test]
fn an_enrolment_hint_has_a_message_and_what_to_do() {
    for key in ["message", "hint"] {
        refused(
            |value| value["connector"]["network"]["enrollHints"][0][key] = " ".into(),
            "must have one line of text for its message and its hint",
        );
    }
}

#[test]
fn links_lead_to_the_server_of_the_enrolment() {
    let manifest = decode(&shipped()).unwrap();
    let network = &manifest.as_connector().unwrap().connector.network;
    let on = |server: &str, box_name: Option<&str>| {
        let links = network.links.iter();
        links
            .map(|link| (link.label.clone(), link.on(server, box_name)))
            .collect::<Vec<_>>()
    };
    let live = |url: &str| ("Live network".to_owned(), Some(url.to_owned()));
    let this = |url: Option<&str>| ("This computer".to_owned(), url.map(str::to_owned));
    assert_eq!(
        on(&network.default_server, None),
        [live("https://communitytokens.org/dashboard"), this(None)]
    );
    let other = "http://127.0.0.1:8080";
    assert_eq!(
        on(other, Some("orange-box")),
        [
            live("http://127.0.0.1:8080/dashboard"),
            this(Some("http://127.0.0.1:8080/hero?box=orange-box"))
        ]
    );
    // A server names the box, so its name stays inside its place.
    assert_eq!(
        on(other, Some("a&b=/../#x y"))[1],
        this(Some(
            "http://127.0.0.1:8080/hero?box=a%26b%3D%2F..%2F%23x%20y"
        ))
    );
    for server in ["javascript:alert(1)", "file:///etc", "not a url", ""] {
        assert_eq!(network.links[0].on(server, None), None, "{server}");
        assert_eq!(network.homepage_on(server), None, "{server}");
    }

    assert_eq!(
        network.homepage_on(&network.default_server).as_deref(),
        Some("https://communitytokens.org/")
    );
    assert_eq!(
        network.homepage_on(other).as_deref(),
        Some("http://127.0.0.1:8080/")
    );
    // One on another site than the network's servers is not moved.
    let mut apart = network.clone();
    apart.homepage = "https://example.org/about".into();
    assert_eq!(
        apart.homepage_on(other).as_deref(),
        Some("https://example.org/about")
    );

    for path in [
        "dashboard",
        "//evil.example",
        "/a b",
        "/{name}",
        "",
        "/\\\\evil.example",
    ] {
        refused(
            |value| value["connector"]["network"]["links"][0]["path"] = path.into(),
            "must be a path on the network's server",
        );
    }
    refused(
        |value| value["connector"]["network"]["links"][0]["label"] = " ".into(),
        "connector.network.links label \" \" must be one line of text",
    );
}

#[test]
fn a_connector_mark_is_an_optional_shipped_image() {
    let manifest = decode(&shipped()).unwrap();
    let presentation = manifest
        .as_connector()
        .unwrap()
        .presentation
        .clone()
        .unwrap();
    assert_eq!(
        presentation.image.as_deref(),
        Some("community-tokens-icon.png")
    );
    assert_eq!(presentation.image_dark, None);
    assert_eq!(
        presentation.credit.as_deref(),
        Some("Community Tokens logo © Economy of Wisdom Foundation, CC BY-NC-ND 4.0")
    );

    // Without a mark the desktop draws a monogram.
    let mut value = shipped();
    value.as_object_mut().unwrap().remove("presentation");
    assert_eq!(
        decode(&value).unwrap().as_connector().unwrap().presentation,
        None
    );

    refused(
        |value| value["presentation"]["image"] = "../logo.png".into(),
        "presentation.image \"../logo.png\" must be a shipped file name",
    );
    refused(
        |value| value["presentation"]["imageDark"] = "logo.gif".into(),
        "presentation.imageDark \"logo.gif\" must be a shipped file name",
    );
    refused(
        |value| value["presentation"]["engineImage"] = "logo.png".into(),
        "unknown field",
    );
    refused(
        |value| value["presentation"]["credit"] = "Logo\n© someone".into(),
        "presentation.credit \"Logo\\n© someone\" must be one line of text",
    );
    refused(
        |value| {
            value["presentation"]
                .as_object_mut()
                .unwrap()
                .remove("image");
        },
        "presentation.imageDark and presentation.credit need an image",
    );
}

#[test]
fn shared_video_and_routeless_endpoints_are_never_offered_and_say_why() {
    assert_eq!(
        ConnectorEndpoint::Chat.offer(),
        Ok(OpenAiGatewayEndpoint::ChatCompletions)
    );
    assert_eq!(
        ConnectorEndpoint::Images.offer(),
        Ok(OpenAiGatewayEndpoint::ImagesGenerations)
    );
    let videos = ConnectorEndpoint::Videos.offer().unwrap_err();
    assert!(videos.contains("shared video is not offered"), "{videos}");
    let speech = ConnectorEndpoint::Speech.offer().unwrap_err();
    assert!(speech.contains("/v1/audio/speech"), "{speech}");
}

#[test]
fn a_connector_with_a_backend_section_or_no_connector_section_is_refused() {
    for section in [
        "worker",
        "access",
        "adapter",
        "models",
        "placement",
        "pipeline",
    ] {
        refused(
            |value| value[section] = serde_json::json!({}),
            &format!("takes no `{section}` section"),
        );
    }
    refused(
        |value| {
            value.as_object_mut().unwrap().remove("connector");
        },
        "needs a `connector` section",
    );
}

#[test]
fn an_inference_backend_with_a_connector_section_is_refused() {
    refused(
        |value| value["kind"] = "inference_backend".into(),
        "an inference_backend manifest takes no `connector` section",
    );
}

#[test]
fn unknown_fields_are_refused_at_every_level() {
    for pointer in [
        "/connector",
        "/connector/network",
        "/connector/secrets/0",
        "/connector/secrets/0/obtain",
        "/connector/secrets/0/deliver",
        "/connector/engineAuth",
        "/connector/commands",
        "/connector/commands/run",
        "/connector/controls",
        "/connector/controls/concurrency",
        "/connector/controls/vouchedOnly",
        "/connector/events",
        "/connector/events/version",
        "/connector/events/map/call",
        "/connector/events/map/call/endpoint",
        "/connector/results",
        "/connector/results/confirm",
        "/connector/stop",
        "/connector/stop/drain",
        "/release",
        "/release/sources/0",
        "/release/sources/0/build",
        "/release/buildTools/0",
        "/release/buildTools/0/minVersion",
        "/variants/0",
    ] {
        refused(
            |value| {
                value.pointer_mut(pointer).unwrap()["surprise"] = true.into();
            },
            "unknown field `surprise`",
        );
    }
}

#[test]
fn templates_name_only_the_closed_variable_set() {
    refused(
        |value| value["connector"]["commands"]["run"]["args"][1] = "{home}".into(),
        "{home}, which is not a template variable",
    );
    refused(
        |value| value["connector"]["commands"]["run"]["args"][1] = "{engine_url".into(),
        "with no matching '}'",
    );
    refused(
        |value| value["connector"]["commands"]["run"]["args"][1] = "engine}".into(),
        "with no '{'",
    );
    refused(
        |value| value["connector"]["commands"]["run"]["args"][1] = "{fd}".into(),
        "appears only in a secret's deliver",
    );
    refused(
        |value| value["connector"]["events"]["args"][1] = "{engine_url}".into(),
        "connector.events.args may not name {engine_url}",
    );
    refused(
        |value| value["connector"]["controls"]["allowTools"]["args"][0] = "{concurrency}".into(),
        "may not name {concurrency}",
    );
    refused(
        |value| value["connector"]["commands"]["run"]["args"] = "run --engine x".into(),
        "invalid type: string",
    );
    // Embedded variables are allowed where the variable is.
    let mut value = shipped();
    value["connector"]["commands"]["run"]["args"][1] = "--engine={engine_url}".into();
    decode(&value).unwrap();
    assert_eq!(
        template_variables("{server_url}/x/{invite_code}").unwrap(),
        [TemplateVariable::ServerUrl, TemplateVariable::InviteCode]
    );
}

#[test]
fn secrets_are_declared_delivered_by_fd_and_used_as_their_persistence_allows() {
    refused(
        |value| value["connector"]["commands"]["run"]["secrets"][0] = "api_key".into(),
        "names secret \"api_key\", which connector.secrets does not declare",
    );
    refused(
        |value| {
            value["connector"]["secrets"][0]["deliver"]["fd"] = serde_json::json!(["--token-fd"])
        },
        "must name {fd} exactly once",
    );
    refused(
        |value| {
            value["connector"]["secrets"][0]["deliver"]["fd"] =
                serde_json::json!(["--token-fd", "{config_path}"])
        },
        "may not name {config_path}",
    );
    refused(
        |value| {
            value["connector"]["secrets"][0]["deliver"] = serde_json::json!({"env": "CT_TOKEN"})
        },
        "unknown field `env`",
    );
    refused(
        |value| {
            value["connector"]["secrets"][0]
                .as_object_mut()
                .unwrap()
                .remove("obtain");
        },
        "keychain secret \"box_token\" must say how it is obtained",
    );
    refused(
        |value| {
            value["connector"]["secrets"][1]["obtain"] =
                serde_json::json!({"command": "enroll", "type": "enrolled", "field": "/k"})
        },
        "per_launch secret \"engine_key\" is generated by Pumas and takes no obtain",
    );
    refused(
        |value| {
            value["connector"]["commands"]["enroll"]["secrets"]
                .as_array_mut()
                .unwrap()
                .push("box_token".into())
        },
        "is obtained from enroll, which cannot also receive it",
    );
    refused(
        |value| value["connector"]["secrets"][0]["obtain"]["field"] = "box_token".into(),
        "must be a JSON pointer",
    );
    refused(
        |value| value["connector"]["secrets"][1]["id"] = "box_token".into(),
        "connector secret \"box_token\" is declared twice",
    );
}

#[test]
fn engine_auth_names_a_per_launch_secret() {
    refused(
        |value| value["connector"]["engineAuth"]["secret"] = "box_token".into(),
        "must be a per_launch secret",
    );
    refused(
        |value| value["connector"]["engineAuth"]["secret"] = "missing".into(),
        "is not a declared secret",
    );
    refused(
        |value| value["connector"]["engineAuth"]["header"] = "Auth orization".into(),
        "must be an HTTP header name",
    );
}

#[test]
fn endpoints_controls_events_results_and_stop_are_checked() {
    refused(
        |value| value["connector"]["endpoints"][0] = "embeddings".into(),
        "unknown variant `embeddings`",
    );
    refused(
        |value| value["connector"]["endpoints"][1] = "chat".into(),
        "connector endpoint chat is listed twice",
    );
    refused(
        |value| {
            value["connector"]["controls"]["concurrency"]["args"] = serde_json::json!(["--slots"])
        },
        "must name {concurrency}",
    );
    refused(
        |value| value["connector"]["controls"]["concurrency"]["max"] = 0.into(),
        "max must be at least 1",
    );
    refused(
        |value| value["connector"]["controls"]["vouchedOnly"]["default"] = "yes".into(),
        "invalid type",
    );
    refused(
        |value| value["connector"]["events"]["map"]["connected"] = "online_now".into(),
        "unknown variant `online_now`",
    );
    refused(
        |value| value["connector"]["events"]["map"]["disconnected"]["outcome"] = "/o".into(),
        "maps to reconnecting, which carries no `outcome`",
    );
    refused(
        |value| {
            value["connector"]["events"]["map"]["disconnected"]["terminalReasons"] =
                serde_json::json!(["box_off"])
        },
        "maps to reconnecting, which carries no `terminalReasons`",
    );
    refused(
        |value| value["connector"]["events"]["map"]["disconnected"]["tokenRefused"] = "t".into(),
        "must be a JSON pointer",
    );
    refused(
        |value| value["connector"]["events"]["map"]["call"]["tokenRefused"] = "/t".into(),
        "maps to call, which carries no `tokenRefused`",
    );
    refused(
        |value| value["connector"]["results"]["tokenRefused"] = serde_json::json!(["internal"]),
        "tokenRefused code \"internal\" must be terminal",
    );
    refused(
        |value| value["connector"]["events"]["map"]["call"]["outcome"] = "outcome".into(),
        "must be a JSON pointer",
    );
    refused(
        |value| value["connector"]["events"]["format"] = "json".into(),
        "unknown variant `json`",
    );
    refused(
        |value| value["connector"]["events"]["version"]["supported"] = serde_json::json!([]),
        "must name at least one version",
    );
    refused(
        |value| value["connector"]["results"]["retry"][0] = "usage".into(),
        "is listed twice; a code is terminal or retried, not both",
    );
    refused(
        |value| value["connector"]["stop"]["abort"]["signal"] = "SIGTERM".into(),
        "must be different signals",
    );
    refused(
        |value| value["connector"]["stop"]["abort"]["signal"] = "SIGKILL".into(),
        "unknown variant `SIGKILL`",
    );
    refused(
        |value| value["connector"]["stop"]["abort"]["windowsEvent"] = "CTRL_BREAK_EVENT".into(),
        "stop.abort takes no windowsEvent",
    );
    refused(
        |value| value["connector"]["stop"]["drain"]["windowsEvent"] = "CTRL_C_EVENT".into(),
        "unknown variant `CTRL_C_EVENT`",
    );
    refused(
        |value| {
            value["connector"]["stop"]["drain"]
                .as_object_mut()
                .unwrap()
                .remove("windowsEvent");
        },
        "must declare stop.drain.windowsEvent",
    );
    // A manifest whose Windows variant is out of scope needs no event.
    let mut value = shipped();
    value["connector"]["stop"]["drain"]
        .as_object_mut()
        .unwrap()
        .remove("windowsEvent");
    let variants = value["variants"].as_array_mut().unwrap();
    variants.retain(|variant| variant["os"] != "windows");
    variants.push(serde_json::json!({
        "id": "windows", "os": "windows", "qualification": "out_of_scope",
        "reason": "not offered"
    }));
    decode(&value).unwrap();
    // A release_binary source names its checksum file, and each variant it
    // installs names its asset.
    refused(
        |value| {
            value["release"]["sources"][1]
                .as_object_mut()
                .unwrap()
                .remove("checksums");
        },
        "needs the file name of its checksum asset",
    );
    refused(
        |value| {
            value["release"]["sources"][2]
                .as_object_mut()
                .unwrap()
                .remove("checksums");
        },
        "needs the file name of its checksum file",
    );
    for base in [
        "http://communitytokens.org/dl/",
        "https://communitytokens.org/dl",
        "https://communitytokens.org/a/../dl/",
        "https://user@communitytokens.org/dl/",
        "https://communitytokens.org/dl/?x=/",
    ] {
        refused(
            |value| value["release"]["sources"][2]["baseUrl"] = base.into(),
            "needs a baseUrl: one normalized https URL ending in /",
        );
    }
    refused(
        |value| value["release"]["sources"][2]["installer"] = "native_archive".into(),
        "must use the release_binary installer",
    );
    refused(
        |value| value["release"]["sources"][2]["versionHeader"] = "X: y".into(),
        "versionHeader must be a header name",
    );
    refused(
        |value| value["release"]["sources"][2]["notices"][0] = "../LICENSE".into(),
        "must be one plain file name",
    );
    refused(
        |value| value["release"]["sources"][2]["repo"] = "a/b".into(),
        "takes no repo or project",
    );
    refused(
        |value| value["release"]["sources"][1]["baseUrl"] = "https://x.example/".into(),
        "which only a direct_download source has",
    );
    refused(
        |value| value["release"]["versionArgs"][0] = "".into(),
        "release.versionArgs must be plain arguments",
    );
    refused(
        |value| {
            value["variants"][1]
                .as_object_mut()
                .unwrap()
                .remove("reason");
        },
        "must give its reason",
    );
    refused(
        |value| {
            value["variants"][0]
                .as_object_mut()
                .unwrap()
                .remove("asset");
        },
        "installs from a release_binary source and must name its asset",
    );
    refused(
        |value| value["variants"][0]["asset"] = "dist/ct-agent".into(),
        "must be one plain file name",
    );
    refused(
        |value| value["variants"][4]["asset"] = "ct-agent".into(),
        "names an asset, which only a release_binary source installs",
    );
    refused(
        |value| value["release"]["sources"][0]["checksums"] = "SHA256SUMS".into(),
        "only the release_binary installer reads",
    );
    refused(
        |value| value["connector"]["network"]["discloses"] = serde_json::json!([]),
        "must name what the network's operator receives",
    );
    refused(
        |value| value["connector"]["network"]["defaultServer"] = "http://x.invalid".into(),
        "must be an https URL",
    );
}

#[test]
fn git_sources_build_from_github_with_a_declared_go_and_nothing_else() {
    let source = "/release/sources/0";
    let edit = |pointer: &'static str, new: serde_json::Value| {
        move |value: &mut serde_json::Value| *value.pointer_mut(pointer).unwrap() = new
    };
    refused(
        edit("/release/sources/0/repo", "gitlab.com/a/b".into()),
        "fetched from github.com only",
    );
    refused(
        |value| {
            value
                .pointer_mut(source)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("ref");
        },
        "needs a ref",
    );
    refused(
        edit("/release/sources/0/ref", "--upload-pack=x".into()),
        "is not a valid branch or tag name",
    );
    refused(
        |value| {
            value
                .pointer_mut(source)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("build");
        },
        "needs a build section",
    );
    refused(
        edit("/release/sources/0/installer", "native_archive".into()),
        "must use the source_build installer",
    );
    refused(
        edit("/release/sources/0/build/tool", "cargo".into()),
        "unknown variant `cargo`, expected `go`",
    );
    refused(
        edit("/release/sources/0/build/sumdb", "on".into()),
        "unknown variant `on`",
    );
    refused(
        edit(
            "/release/sources/0/build/moduleProxy",
            "https://proxy.golang.org,direct".into(),
        ),
        "must be one https URL with no fallback list",
    );
    refused(
        edit("/release/sources/0/build/package", "../cmd/x".into()),
        "must be a package path inside the repository",
    );
    refused(
        edit(
            "/release/buildTools/0/minVersion/directive",
            "toolchain".into(),
        ),
        "unknown variant `toolchain`",
    );
    refused(
        edit("/release/buildTools/0/minVersion/from", "1.22".into()),
        "unknown variant `1.22`",
    );
    refused(
        edit("/release/buildTools", serde_json::json!([])),
        "builds with go, which release.buildTools does not declare",
    );
    refused(
        edit("/release/entry/linux", "bin/ct-agent".into()),
        "must be one plain file name",
    );
    refused(
        edit("/variants/0/source", "upstream".into()),
        "names source \"upstream\", which release.sources does not declare",
    );
    refused(
        |value| {
            value["release"]["sources"][0] = serde_json::json!({
                "id": "gh", "kind": "github_release", "installer": "source_build",
                "repo": "example/engine"
            })
        },
        "only builds a git_source",
    );
    refused(
        |value| {
            value["release"]["sources"][0] = serde_json::json!({
                "id": "gh", "kind": "github_release", "installer": "native_archive",
                "repo": "example/engine", "ref": "main"
            })
        },
        "github_release source \"gh\" takes no ref",
    );
}
