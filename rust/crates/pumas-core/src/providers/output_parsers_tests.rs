//! Parser selection from fixture model folders, against the parsers the
//! shipped vLLM and SGLang manifests declare.
//!
//! Each fixture holds only the lines of its family's own files that carry the
//! markers, as Transformers saves them: `config.json`, and the chat template
//! in `tokenizer_config.json` or `chat_template.jinja`.

use std::collections::BTreeMap;
use std::path::Path;

use super::*;
use crate::models::{ParserChoiceSource, ServedOutputParsing};
use crate::providers::openai_server::OpenAiServerLaunch;
use crate::providers::preset_options::PresetOptionKind;

fn launch(plugin: &str) -> OpenAiServerLaunch {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../launcher-data/plugins")
        .join(format!("{plugin}.json"));
    let json = std::fs::read_to_string(&path).unwrap();
    let manifest = crate::plugins::PluginManifest::decode(plugin, &json).unwrap();
    manifest
        .as_inference_backend()
        .unwrap()
        .openai_server_spec()
        .unwrap()
        .launch
}

/// A model folder: `config.json` plus the chat-template files given.
pub(crate) struct Fixture {
    pub(crate) dir: tempfile::TempDir,
}

impl Fixture {
    pub(crate) fn new(config: serde_json::Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
        Self { dir }
    }

    pub(crate) fn tokenizer_template(self, template: &str) -> Self {
        let config = serde_json::json!({"chat_template": template, "eos_token": "<|im_end|>"});
        std::fs::write(
            self.dir.path().join("tokenizer_config.json"),
            config.to_string(),
        )
        .unwrap();
        self
    }

    pub(crate) fn jinja_template(self, template: &str) -> Self {
        std::fs::write(self.dir.path().join("chat_template.jinja"), template).unwrap();
        self
    }

    pub(crate) async fn format(&self) -> ModelFormat {
        ModelFormat::read(self.dir.path()).await
    }
}

/// Qwen3-8B: Hermes-style JSON tool calls in `<tool_call>`, and a
/// switchable `<think>` block (`enable_thinking`).
pub(crate) fn qwen3() -> Fixture {
    Fixture::new(serde_json::json!({"model_type": "qwen3", "architectures": ["Qwen3ForCausalLM"]}))
        .tokenizer_template(concat!(
            "{%- if tools %}{{- '<|im_start|>system\\n' }}",
            "{{- \"# Tools\\n\\nYou may call one or more functions to assist with the user query.",
            "\\n\\nYou are provided with function signatures within <tools></tools> XML tags:\\n<tools>\" }}",
            "{{- \"For each function call, return a json object with function name and arguments within ",
            "<tool_call></tool_call> XML tags:\\n<tool_call>\\n{\\\"name\\\": <function-name>, ",
            "\\\"arguments\\\": <args-json-object>}\\n</tool_call><|im_end|>\\n\" }}{%- endif %}",
            "{%- if enable_thinking is defined and enable_thinking is false %}",
            "{{- '<think>\\n\\n</think>\\n\\n' }}{%- endif %}",
        ))
}

/// Qwen3.6: XML tool calls (`<function=`, `<parameter=`) inside
/// `<tool_call>`, in `chat_template.jinja`, and the same `<think>` switch.
fn qwen3_xml() -> Fixture {
    Fixture::new(serde_json::json!({
        "model_type": "qwen3_5",
        "architectures": ["Qwen3_5ForConditionalGeneration"]
    }))
    .jinja_template(concat!(
        "{{- '<tool_call>\\n<function=example_function_name>\\n<parameter=example_parameter_1>\\n",
        "value_1\\n</parameter>\\n</function>\\n</tool_call>' }}",
        "{%- if enable_thinking is defined and enable_thinking is false %}",
        "{{- '<think>\\n\\n</think>\\n\\n' }}{%- endif %}",
    ))
}

/// Llama 3.1 Instruct: JSON function calls asked for in the user turn.
fn llama3() -> Fixture {
    Fixture::new(serde_json::json!({"model_type": "llama", "architectures": ["LlamaForCausalLM"]}))
        .tokenizer_template(concat!(
            "{{- '<|start_header_id|>user<|end_header_id|>\\n\\n' -}}",
            "{{- \"Given the following functions, please respond with a JSON for a function call ",
            "with its proper arguments that best answers the given prompt.\\n\\n\" }}",
            "{{- '<|eot_id|>' }}",
        ))
}

/// Mistral 7B Instruct v0.3: `[AVAILABLE_TOOLS]` and `[TOOL_CALLS]`.
fn mistral() -> Fixture {
    Fixture::new(
        serde_json::json!({"model_type": "mistral", "architectures": ["MistralForCausalLM"]}),
    )
    .tokenizer_template(concat!(
        "{{- '[AVAILABLE_TOOLS] [' }}{%- for tool in tools %}{{- tool|tojson }}{%- endfor %}",
        "{{- '[/AVAILABLE_TOOLS]' }}{{- '[TOOL_CALLS] [' }}",
    ))
}

/// Hermes 3 (a Llama fine-tune with ChatML): `<tools>` and `<tool_call>`.
fn hermes() -> Fixture {
    Fixture::new(serde_json::json!({"model_type": "llama", "architectures": ["LlamaForCausalLM"]}))
        .tokenizer_template(concat!(
            "{{- '<|im_start|>system\\nYou are a function calling AI model. You are provided ",
            "with function signatures within <tools></tools> XML tags.' }}",
            "{{- '<tool_call>\\n{\"name\": <function-name>, \"arguments\": <args-dict>}\\n</tool_call>' }}",
        ))
}

/// Tiny Aya (Cohere2): a chat template with no tool-call or thinking markup.
pub(crate) fn unknown_family() -> Fixture {
    Fixture::new(
        serde_json::json!({"model_type": "cohere2", "architectures": ["Cohere2ForCausalLM"]}),
    )
    .tokenizer_template(
        "{{ bos_token }}{% for message in messages %}<|START_OF_TURN_TOKEN|>\
             {{ message['content'] }}<|END_OF_TURN_TOKEN|>{% endfor %}",
    )
}

fn chosen(launch: &OpenAiServerLaunch, kind: ParserKind, format: &ModelFormat) -> Option<String> {
    launch
        .parsers(kind)
        .unwrap()
        .matching(format)
        .map(str::to_owned)
}

#[tokio::test]
async fn each_family_selects_the_parser_its_own_files_show_on_vllm() {
    let vllm = launch("vllm");
    for (fixture, tool_calls, reasoning) in [
        (qwen3(), Some("hermes"), Some("qwen3")),
        (qwen3_xml(), Some("qwen3_coder"), Some("qwen3")),
        (llama3(), Some("llama3_json"), None),
        (mistral(), Some("mistral"), None),
        (hermes(), Some("hermes"), None),
        (unknown_family(), None, None),
    ] {
        let format = fixture.format().await;
        let label = format.model_type.clone();
        assert_eq!(
            chosen(&vllm, ParserKind::ToolCalls, &format).as_deref(),
            tool_calls,
            "{label:?}"
        );
        assert_eq!(
            chosen(&vllm, ParserKind::Reasoning, &format).as_deref(),
            reasoning,
            "{label:?}"
        );
    }
}

#[tokio::test]
async fn sglang_names_the_same_formats_with_its_own_parsers() {
    let sglang = launch("sglang");
    for (fixture, tool_calls, reasoning) in [
        (qwen3(), Some("qwen"), Some("qwen3")),
        (qwen3_xml(), Some("qwen3_coder"), Some("qwen3")),
        (llama3(), Some("llama3"), None),
        (mistral(), Some("mistral"), None),
        // A Llama fine-tune with Hermes markup is not Qwen: SGLang's own
        // Hermes parser reads it.
        (hermes(), Some("hermes"), None),
        (unknown_family(), None, None),
    ] {
        let format = fixture.format().await;
        let label = format.model_type.clone();
        assert_eq!(
            chosen(&sglang, ParserKind::ToolCalls, &format).as_deref(),
            tool_calls,
            "{label:?}"
        );
        assert_eq!(
            chosen(&sglang, ParserKind::Reasoning, &format).as_deref(),
            reasoning,
            "{label:?}"
        );
    }
}

#[tokio::test]
async fn a_launch_adds_each_selected_parsers_arguments_and_reports_it() {
    let vllm = launch("vllm");
    let format = qwen3().format().await;
    let (args, parsers) = vllm.output_parsers("vLLM", &format, &BTreeMap::new());
    assert_eq!(
        args,
        [
            "--enable-auto-tool-choice",
            "--tool-call-parser",
            "hermes",
            "--reasoning-parser",
            "qwen3"
        ]
    );
    assert_eq!(
        parsers.tool_calls,
        Some(ServedOutputParsing::selected(
            "hermes",
            ParserChoiceSource::Model
        ))
    );
    assert_eq!(
        parsers.reasoning,
        Some(ServedOutputParsing::selected(
            "qwen3",
            ParserChoiceSource::Model
        ))
    );

    let sglang = launch("sglang");
    let (args, _) = sglang.output_parsers("SGLang", &format, &BTreeMap::new());
    assert_eq!(
        args,
        ["--tool-call-parser", "qwen", "--reasoning-parser", "qwen3"]
    );
}

#[tokio::test]
async fn an_unknown_family_serves_without_parsers_and_says_why() {
    let vllm = launch("vllm");
    let format = unknown_family().format().await;
    let (args, parsers) = vllm.output_parsers("vLLM", &format, &BTreeMap::new());
    assert!(args.is_empty(), "{args:?}");
    let tool_calls = parsers.tool_calls.unwrap();
    assert!(!tool_calls.available);
    assert_eq!(tool_calls.parser, None);
    assert_eq!(
        tool_calls.reason.as_deref(),
        Some(
            "the model's chat template (tokenizer_config.json) and config.json (model_type \
             \"cohere2\", architectures [\"Cohere2ForCausalLM\"]) match none of the vLLM \
             plugin's tool-call parser rules, so vLLM runs without one; choose one in the \
             preset's Tool-call parser option"
        )
    );
    let reasoning = parsers.reasoning.unwrap();
    assert!(!reasoning.available);
    assert!(
        reasoning
            .reason
            .as_deref()
            .unwrap()
            .contains("reasoning parser rules"),
        "{reasoning:?}"
    );
}

#[tokio::test]
async fn a_model_without_a_chat_template_or_readable_metadata_says_so() {
    let fixture = Fixture::new(serde_json::json!({"model_type": "gpt2"}));
    std::fs::write(
        fixture.dir.path().join("tokenizer_config.json"),
        "{not json",
    )
    .unwrap();
    let format = fixture.format().await;
    assert_eq!(format.unreadable, ["tokenizer_config.json"]);
    let (_, parsers) = launch("vllm").output_parsers("vLLM", &format, &BTreeMap::new());
    let reason = parsers.tool_calls.unwrap().reason.unwrap();
    assert!(
        reason.starts_with(
            "the model has no chat template and config.json (model_type \"gpt2\") match none"
        ),
        "{reason}"
    );
    assert!(
        reason.ends_with("(tokenizer_config.json is not readable JSON)"),
        "{reason}"
    );
}

#[tokio::test]
async fn a_preset_choice_overrides_the_model_and_off_serves_without() {
    let vllm = launch("vllm");
    let format = qwen3().format().await;
    let choices = BTreeMap::from([
        (
            "tool_call_parser".to_string(),
            "llama4_pythonic".to_string(),
        ),
        ("reasoning_parser".to_string(), OFF_CHOICE.to_string()),
    ]);
    let (args, parsers) = vllm.output_parsers("vLLM", &format, &choices);
    // The preset option's own arguments pass the chosen parser.
    assert!(args.is_empty(), "{args:?}");
    assert_eq!(
        parsers.tool_calls,
        Some(ServedOutputParsing::selected(
            "llama4_pythonic",
            ParserChoiceSource::Preset
        ))
    );
    assert_eq!(
        parsers.reasoning,
        Some(ServedOutputParsing::unavailable(
            "the serving preset turns the reasoning parser off (Reasoning parser option)"
        ))
    );
}

#[test]
fn each_kind_projects_to_a_preset_option_whose_choices_pass_their_parser() {
    let vllm = launch("vllm");
    let options = vllm.parser_preset_options("vLLM");
    let ids: Vec<_> = options.iter().map(|option| option.id.as_str()).collect();
    assert_eq!(ids, ["tool_call_parser", "reasoning_parser"]);
    let PresetOptionKind::Choice { default, choices } = &options[0].kind else {
        panic!("{:?}", options[0].kind);
    };
    assert_eq!(default, AUTOMATIC_CHOICE);
    let summary: Vec<(&str, Option<Vec<String>>)> = choices
        .iter()
        .map(|choice| (choice.id.as_str(), choice.args.clone()))
        .collect();
    let pass = |parser: &str| {
        Some(vec![
            "--enable-auto-tool-choice".to_string(),
            "--tool-call-parser".to_string(),
            parser.to_string(),
        ])
    };
    assert_eq!(
        summary,
        [
            ("auto", None),
            ("off", Some(Vec::new())),
            ("openai", pass("openai")),
            ("qwen3_coder", pass("qwen3_coder")),
            ("hermes", pass("hermes")),
            ("mistral", pass("mistral")),
            ("llama3_json", pass("llama3_json")),
            ("pythonic", pass("pythonic")),
            ("llama4_pythonic", pass("llama4_pythonic")),
        ]
    );
    // SGLang's hyphenated names take ids a preset can store.
    let sglang = launch("sglang");
    let PresetOptionKind::Choice { choices, .. } = &sglang.parser_preset_options("SGLang")[1].kind
    else {
        unreachable!()
    };
    let deepseek = choices
        .iter()
        .find(|choice| choice.label == "deepseek-r1")
        .unwrap();
    assert_eq!(deepseek.id, "deepseek_r1");
    assert_eq!(
        deepseek.args,
        Some(vec!["--reasoning-parser".into(), "deepseek-r1".into()])
    );
}

#[test]
fn a_rule_matches_only_when_every_condition_it_declares_holds() {
    let rule = ParserRule {
        parser: "qwen".into(),
        model_types: vec!["qwen3".into()],
        architectures: Vec::new(),
        chat_template_contains: vec!["<tool_call>".into()],
    };
    let format = |model_type: &str, template: &str| ModelFormat {
        model_type: Some(model_type.into()),
        chat_template: template.into(),
        ..ModelFormat::default()
    };
    assert!(rule.matches(&format("qwen3", "x <tool_call> y")));
    assert!(!rule.matches(&format("llama", "x <tool_call> y")));
    assert!(!rule.matches(&format("qwen3", "no markup")));
    let architecture = ParserRule {
        parser: "openai".into(),
        model_types: Vec::new(),
        architectures: vec!["GptOssForCausalLM".into()],
        chat_template_contains: Vec::new(),
    };
    let gpt_oss = ModelFormat {
        architectures: vec!["GptOssForCausalLM".into()],
        ..ModelFormat::default()
    };
    assert!(architecture.matches(&gpt_oss));
    // A rule that checks nothing matches nothing.
    let empty = ParserRule {
        parser: "any".into(),
        model_types: Vec::new(),
        architectures: Vec::new(),
        chat_template_contains: Vec::new(),
    };
    assert!(!empty.matches(&gpt_oss));
}

#[test]
fn named_templates_in_tokenizer_config_are_all_read() {
    let named = serde_json::json!([
        {"name": "default", "template": "plain"},
        {"name": "tool_use", "template": "<tool_call>"}
    ]);
    assert_eq!(templates_in(Some(&named)), ["plain", "<tool_call>"]);
    assert!(templates_in(Some(&serde_json::json!(3))).is_empty());
    assert!(templates_in(None).is_empty());
}

#[test]
fn malformed_declarations_are_refused_with_their_reason() {
    let selection = ParserSelection {
        args: vec!["--tool-call-parser".into(), "{model}".into()],
        rules: vec![
            ParserRule {
                parser: "Auto".into(),
                model_types: Vec::new(),
                architectures: Vec::new(),
                chat_template_contains: Vec::new(),
            },
            ParserRule {
                parser: "bad name".into(),
                model_types: vec![String::new()],
                architectures: Vec::new(),
                chat_template_contains: Vec::new(),
            },
        ],
        other_parsers: vec!["a-b".into(), "a_b".into()],
    };
    let mut reasons = Vec::new();
    selection.violations(ParserKind::ToolCalls, &mut |reason| reasons.push(reason));
    let expected = [
        "worker.launch.toolCalls.args must pass {value} and nothing else",
        "worker.launch.toolCalls.rules[0] (\"Auto\") checks nothing",
        "worker.launch.toolCalls.rules[1] has an empty condition",
        "worker.launch.toolCalls parser \"Auto\" takes the preset choice \"auto\"",
        "worker.launch.toolCalls parser \"bad name\" must be ASCII letters",
        "worker.launch.toolCalls parser \"a_b\" takes the preset choice \"a_b\"",
    ];
    assert_eq!(reasons.len(), expected.len(), "{reasons:#?}");
    for (reason, expected) in reasons.iter().zip(expected) {
        assert!(reason.starts_with(expected), "{reason}");
    }
    assert_eq!(preset_choice_id("deepseek-r1"), "deepseek_r1");
    assert_eq!(preset_choice_id("3b.v2"), "p_3b_v2");
}
