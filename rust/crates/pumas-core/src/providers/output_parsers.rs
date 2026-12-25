//! The parsers a Tier 1 OpenAI-compatible server needs to turn a model's own
//! output format into OpenAI fields: its tool-call markup into `tool_calls`,
//! and its thinking into a reasoning field apart from the answer (ADR 0014,
//! section 4).
//!
//! vLLM and SGLang run no such parser unless their launch names one, and
//! each names its parsers its own way. A plugin's manifest therefore
//! declares, for each kind of parser, the arguments that pass one and
//! ordered rules. Each rule maps what a model's own files show (markers in
//! its chat template, `config.json`'s `model_type` and `architectures`) to
//! the parser for that format. When Pumas serves a model it reads those
//! files from the model's library package and passes the first match. With
//! no match the server runs without that parser, and the serving says so
//! with the reason. A serving preset may choose a declared parser, or none,
//! through the preset option each kind projects to. No code here names a
//! model, a family or a parser.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::models::{ParserChoiceSource, ParserUnavailableReason, ServedOutputParsing};
use crate::plugins::manifest::placeholders_only;
use crate::providers::preset_options::{
    PresetOption, PresetOptionChoice, PresetOptionKind, MAX_PRESET_ID_LEN,
};

/// The placeholder for a parser's name in its arguments.
pub const PARSER_PLACEHOLDER: &str = "{value}";
/// The preset choice that lets the plugin's rules choose from the model.
pub const AUTOMATIC_CHOICE: &str = "auto";
/// The preset choice that serves without the parser.
pub const OFF_CHOICE: &str = "off";

/// A kind of output a server parses only when its launch names a parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParserKind {
    /// Tool-call markup into OpenAI `tool_calls`.
    ToolCalls,
    /// Thinking into a reasoning field apart from the answer.
    Reasoning,
}

impl ParserKind {
    pub const ALL: [Self; 2] = [Self::ToolCalls, Self::Reasoning];

    /// The id of the preset option this kind projects to.
    pub fn preset_option_id(self) -> &'static str {
        match self {
            Self::ToolCalls => "tool_call_parser",
            Self::Reasoning => "reasoning_parser",
        }
    }

    /// The manifest field (`worker.launch.<field>`), for refusals.
    pub fn manifest_field(self) -> &'static str {
        match self {
            Self::ToolCalls => "toolCalls",
            Self::Reasoning => "reasoning",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::ToolCalls => "tool-call parser",
            Self::Reasoning => "reasoning parser",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ToolCalls => "Tool-call parser",
            Self::Reasoning => "Reasoning parser",
        }
    }

    fn purpose(self) -> &'static str {
        match self {
            Self::ToolCalls => {
                "turns the model's tool-call markup into OpenAI tool_calls, so requests with \
                 tools work"
            }
            Self::Reasoning => {
                "returns the model's thinking in its own field, apart from the answer"
            }
        }
    }

    /// The serving outcome when `server`'s plugin declares no parsers of
    /// this kind.
    pub fn undeclared(self, server: &str) -> ServedOutputParsing {
        ServedOutputParsing::unavailable(
            ParserUnavailableReason::NotDeclared,
            format!(
                "the {server} plugin declares no {}s, so {server} runs without one",
                self.noun()
            ),
        )
    }
}

/// How a plugin passes one kind of parser and chooses it for a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ParserSelection {
    /// The arguments that pass a parser, with `{value}` for its name.
    pub args: Vec<String>,
    /// In order: the first rule a model matches names its parser.
    pub rules: Vec<ParserRule>,
    /// Parsers a preset may choose that no rule selects.
    #[serde(default)]
    pub other_parsers: Vec<String>,
}

/// One rule: the parser for models whose files show all of its conditions.
/// A condition left empty is not checked; a rule checks at least one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ParserRule {
    /// The server's own name for the parser.
    pub parser: String,
    /// `config.json` `model_type` is one of these.
    #[serde(default)]
    pub model_types: Vec<String>,
    /// `config.json` `architectures` names one of these.
    #[serde(default)]
    pub architectures: Vec<String>,
    /// The chat template contains every one of these.
    #[serde(default)]
    pub chat_template_contains: Vec<String>,
}

impl ParserRule {
    /// Whether `model` shows every condition of this rule.
    pub fn matches(&self, model: &ModelFormat) -> bool {
        let model_type = self.model_types.is_empty()
            || model
                .model_type
                .as_ref()
                .is_some_and(|declared| self.model_types.contains(declared));
        let architecture = self.architectures.is_empty()
            || model
                .architectures
                .iter()
                .any(|declared| self.architectures.contains(declared));
        let template = self
            .chat_template_contains
            .iter()
            .all(|marker| model.chat_template.contains(marker.as_str()));
        self.has_condition() && model_type && architecture && template
    }

    fn has_condition(&self) -> bool {
        !(self.model_types.is_empty()
            && self.architectures.is_empty()
            && self.chat_template_contains.is_empty())
    }
}

/// What a launch passes for one kind of parser, and what the serving reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParserChoice {
    /// Arguments the launch adds. A parser the preset chose is passed by the
    /// preset option's own arguments, so this is empty for it.
    pub args: Vec<String>,
    pub outcome: ServedOutputParsing,
}

impl ParserSelection {
    /// Every parser a preset may choose, once each: the rules' in order,
    /// then the others.
    pub fn parsers(&self) -> Vec<&str> {
        let mut parsers: Vec<&str> = Vec::new();
        let declared = self
            .rules
            .iter()
            .map(|rule| rule.parser.as_str())
            .chain(self.other_parsers.iter().map(String::as_str));
        for parser in declared {
            if !parsers.contains(&parser) {
                parsers.push(parser);
            }
        }
        parsers
    }

    /// The parser the first rule `model` matches names.
    pub fn matching(&self, model: &ModelFormat) -> Option<&str> {
        self.rules
            .iter()
            .find(|rule| rule.matches(model))
            .map(|rule| rule.parser.as_str())
    }

    /// The arguments that pass `parser`.
    pub fn args_for(&self, parser: &str) -> Vec<String> {
        self.args
            .iter()
            .map(|template| template.replace(PARSER_PLACEHOLDER, parser))
            .collect()
    }

    /// The preset option a preset chooses this kind's parser with:
    /// automatic (the default), off, or one of the declared parsers.
    pub fn preset_option(&self, kind: ParserKind, server: &str) -> PresetOption {
        let mut choices = vec![
            PresetOptionChoice {
                id: AUTOMATIC_CHOICE.into(),
                label: "Automatic (from the model's chat template and config.json)".into(),
                args: None,
                host_slots: Vec::new(),
            },
            PresetOptionChoice {
                id: OFF_CHOICE.into(),
                label: "Off".into(),
                args: Some(Vec::new()),
                host_slots: Vec::new(),
            },
        ];
        choices.extend(self.parsers().into_iter().map(|parser| PresetOptionChoice {
            id: preset_choice_id(parser),
            label: parser.to_string(),
            args: Some(self.args_for(parser)),
            host_slots: Vec::new(),
        }));
        PresetOption {
            id: kind.preset_option_id().into(),
            label: kind.label().into(),
            description: format!(
                "The {server} parser that {}. Automatic chooses one from the model's chat \
                 template and config.json, and serves without one when none matches; the \
                 serving reports which. Off serves without one.",
                kind.purpose()
            ),
            modes: Vec::new(),
            device_modes: Vec::new(),
            placement: false,
            kind: PresetOptionKind::Choice {
                default: AUTOMATIC_CHOICE.into(),
                choices,
            },
        }
    }

    /// What a launch of `model` on `server` passes for this kind, given the
    /// preset's choice (`None` is the default, automatic).
    pub fn choose(
        &self,
        kind: ParserKind,
        server: &str,
        model: &ModelFormat,
        preset_choice: Option<&str>,
    ) -> ParserChoice {
        let none = |reason: ParserUnavailableReason, detail: String| ParserChoice {
            args: Vec::new(),
            outcome: ServedOutputParsing::unavailable(reason, detail),
        };
        match preset_choice.unwrap_or(AUTOMATIC_CHOICE) {
            AUTOMATIC_CHOICE => match self.matching(model) {
                Some(parser) => ParserChoice {
                    args: self.args_for(parser),
                    outcome: ServedOutputParsing::selected(parser, ParserChoiceSource::Model),
                },
                None => none(
                    ParserUnavailableReason::NoMatchingRule,
                    format!(
                        "{} match none of the {server} plugin's {} rules, so {server} runs \
                     without one; choose one in the preset's {} option{}",
                        model.describe(),
                        kind.noun(),
                        kind.label(),
                        model.unreadable_note()
                    ),
                ),
            },
            OFF_CHOICE => none(
                ParserUnavailableReason::PresetOff,
                format!(
                    "the serving preset turns the {} off ({} option)",
                    kind.noun(),
                    kind.label()
                ),
            ),
            chosen => match self
                .parsers()
                .into_iter()
                .find(|parser| preset_choice_id(parser) == chosen)
            {
                Some(parser) => ParserChoice {
                    args: Vec::new(),
                    outcome: ServedOutputParsing::selected(parser, ParserChoiceSource::Preset),
                },
                // Refused before launch; kept so the outcome stays truthful.
                None => none(
                    ParserUnavailableReason::NotDeclared,
                    format!(
                        "the serving preset chooses {chosen:?}, which is none of the {server} \
                         plugin's {}s",
                        kind.noun()
                    ),
                ),
            },
        }
    }

    /// Why this declaration is malformed, through `fail`.
    pub fn violations(&self, kind: ParserKind, fail: &mut impl FnMut(String)) {
        let field = format!("worker.launch.{}", kind.manifest_field());
        let only_value =
            |arg: &str| !arg.trim().is_empty() && placeholders_only(arg, &[PARSER_PLACEHOLDER]);
        if !self.args.iter().any(|arg| arg.contains(PARSER_PLACEHOLDER))
            || !self.args.iter().all(|arg| only_value(arg))
        {
            fail(format!(
                "{field}.args must pass {PARSER_PLACEHOLDER} and nothing else"
            ));
        }
        for (index, rule) in self.rules.iter().enumerate() {
            if !rule.has_condition() {
                fail(format!(
                    "{field}.rules[{index}] ({:?}) checks nothing; give it modelTypes, \
                     architectures or chatTemplateContains",
                    rule.parser
                ));
            }
            let empty = rule
                .model_types
                .iter()
                .chain(&rule.architectures)
                .chain(&rule.chat_template_contains)
                .any(|value| value.is_empty());
            if empty {
                fail(format!("{field}.rules[{index}] has an empty condition"));
            }
        }
        let mut ids = Vec::new();
        for parser in self.parsers() {
            let name_ok = parser
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
                && parser
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                && parser.len() <= MAX_PRESET_ID_LEN;
            if !name_ok {
                fail(format!(
                    "{field} parser {parser:?} must be ASCII letters, digits, '_', '-' and \
                     '.', and at most {MAX_PRESET_ID_LEN} characters, the length of the preset \
                     choice id it becomes"
                ));
            }
            let id = preset_choice_id(parser);
            if id == AUTOMATIC_CHOICE || id == OFF_CHOICE || ids.contains(&id) {
                fail(format!(
                    "{field} parser {parser:?} takes the preset choice {id:?}, which another \
                     choice already has"
                ));
            }
            ids.push(id);
        }
    }
}

/// The preset choice id of `parser`: lowercase, with every character a
/// choice id may not hold as `_`, and `p_` before one that does not start
/// with a letter.
pub fn preset_choice_id(parser: &str) -> String {
    let id: String = parser
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '_'
            }
        })
        .collect();
    if id.starts_with(|c: char| c.is_ascii_lowercase()) {
        id
    } else {
        format!("p_{id}")
    }
}

/// What a model's own files show about its output format.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelFormat {
    /// `config.json` `model_type`.
    pub model_type: Option<String>,
    /// `config.json` `architectures`.
    pub architectures: Vec<String>,
    /// Every chat template the model ships, joined; empty without one.
    pub chat_template: String,
    /// Files that hold a chat template, for the reason when nothing matches.
    pub template_files: Vec<&'static str>,
    /// Metadata files the package has that could not be read.
    pub unreadable: Vec<&'static str>,
    /// Why each of [`Self::unreadable`] could not be read, in its order.
    pub unreadable_reasons: Vec<String>,
}

/// The chat template's own file, as Transformers saves it.
const CHAT_TEMPLATE_FILE: &str = "chat_template.jinja";
/// The folder of named templates (`tool_use.jinja`, ...) Transformers saves
/// beside [`CHAT_TEMPLATE_FILE`] (`CHAT_TEMPLATE_DIR` in
/// `transformers/utils/hub.py`), and how a reason names it.
pub(crate) const NAMED_TEMPLATES_DIR: &str = "additional_chat_templates";
const NAMED_TEMPLATES_LABEL: &str = "additional_chat_templates/";
/// The model's architecture metadata.
const CONFIG_FILE: &str = "config.json";
/// Files whose JSON holds `chat_template`: a string, or named templates,
/// in the order Transformers falls back to them after
/// [`CHAT_TEMPLATE_FILE`].
const TEMPLATE_JSON_FILES: [&str; 2] = ["chat_template.json", "tokenizer_config.json"];

impl ModelFormat {
    /// Read the model's format from its package directory: `config.json`,
    /// and the chat templates the server renders. That is the first source
    /// that holds one: `chat_template.jinja` with the named templates in
    /// `additional_chat_templates/`, then `chat_template` in `chat_template.json`, then
    /// in `tokenizer_config.json`. A stale template left in a later source
    /// does not choose the parser. A file that is missing shows nothing.
    pub async fn read(package: &Path) -> Self {
        let mut format = Self::default();
        if let Some(config) = format.json(package, CONFIG_FILE).await {
            format.model_type = config
                .get("model_type")
                .and_then(Value::as_str)
                .map(str::to_owned);
            format.architectures = config
                .get("architectures")
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
        }
        match read_text(&package.join(CHAT_TEMPLATE_FILE)).await {
            Ok(Some(template)) => format.add_template(CHAT_TEMPLATE_FILE, &template),
            Ok(None) => {}
            Err(reason) => format.refuse(CHAT_TEMPLATE_FILE, reason),
        }
        match named_templates(&package.join(NAMED_TEMPLATES_DIR)).await {
            Ok(templates) => {
                for template in templates {
                    format.add_template(NAMED_TEMPLATES_LABEL, &template);
                }
            }
            Err(reason) => format.refuse(NAMED_TEMPLATES_LABEL, reason),
        }
        for file in TEMPLATE_JSON_FILES {
            // An earlier source that exists but cannot be read is the one
            // the server renders: a later file's template stands for
            // nothing.
            if !format.chat_template.is_empty() || format.unreadable_templates().is_some() {
                break;
            }
            let templates = match format.json(package, file).await {
                Some(json) => templates_in(json.get("chat_template")),
                None => Vec::new(),
            };
            for template in templates {
                format.add_template(file, &template);
            }
        }
        format
    }

    /// Why a chat template may be missing: each template file that exists
    /// but could not be read, with why, or `None` when every one read.
    pub fn unreadable_templates(&self) -> Option<String> {
        let files: Vec<_> = self
            .unreadable
            .iter()
            .zip(&self.unreadable_reasons)
            .filter(|(file, _)| **file != CONFIG_FILE)
            .map(|(file, reason)| format!("{file}: {reason}"))
            .collect();
        (!files.is_empty()).then(|| files.join("; "))
    }

    fn refuse(&mut self, file: &'static str, reason: String) {
        self.unreadable.push(file);
        self.unreadable_reasons.push(reason);
    }

    async fn json(&mut self, package: &Path, file: &'static str) -> Option<Value> {
        let bytes = match tokio::fs::read(package.join(file)).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                self.refuse(file, error.to_string());
                return None;
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(json) => Some(json),
            Err(error) => {
                self.refuse(file, format!("not valid JSON ({error})"));
                None
            }
        }
    }

    fn add_template(&mut self, file: &'static str, template: &str) {
        if template.trim().is_empty() {
            return;
        }
        if !self.chat_template.is_empty() {
            self.chat_template.push('\n');
        }
        self.chat_template.push_str(template);
        if !self.template_files.contains(&file) {
            self.template_files.push(file);
        }
    }

    /// What was read, in words, opening a sentence.
    fn describe(&self) -> String {
        let template = match self.template_files.as_slice() {
            [] => "the model has no chat template".to_string(),
            files => format!("the model's chat template ({})", files.join(", ")),
        };
        let config = match (&self.model_type, self.architectures.as_slice()) {
            (Some(model_type), []) => format!("config.json (model_type {model_type:?})"),
            (Some(model_type), architectures) => {
                format!("config.json (model_type {model_type:?}, architectures {architectures:?})")
            }
            (None, []) => "config.json (no model_type)".to_string(),
            (None, architectures) => format!("config.json (architectures {architectures:?})"),
        };
        format!("{template} and {config}")
    }

    /// The metadata files that could not be read and why, closing a
    /// sentence.
    fn unreadable_note(&self) -> String {
        let files: Vec<_> = self
            .unreadable
            .iter()
            .zip(&self.unreadable_reasons)
            .map(|(file, reason)| format!("{file} could not be read: {reason}"))
            .collect();
        match files.as_slice() {
            [] => String::new(),
            files => format!(" ({})", files.join("; ")),
        }
    }
}

/// A text file's contents: `None` when it does not exist, and why when it
/// exists but cannot be read as UTF-8 text.
async fn read_text(path: &Path) -> Result<Option<String>, String> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            Err("not UTF-8 text".to_string())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// The named templates (`*.jinja`) in an `additional_chat_templates/` folder, in name
/// order. A missing folder holds none; one that exists but cannot be
/// listed, or holds a template that cannot be read, is an error.
async fn named_templates(dir: &Path) -> Result<Vec<String>, String> {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|e| e.to_string())? {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "jinja") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut templates = Vec::new();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let template = read_text(&path)
            .await
            .map_err(|reason| format!("{name}: {reason}"))?;
        templates.extend(template);
    }
    Ok(templates)
}

/// The templates a `chat_template` value holds: one string, or Transformers'
/// list of named templates (`[{"name", "template"}]`).
fn templates_in(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(template)) => vec![template.clone()],
        Some(Value::Array(named)) => named
            .iter()
            .filter_map(|entry| entry.get("template").and_then(Value::as_str))
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "output_parsers_tests.rs"]
mod tests;
