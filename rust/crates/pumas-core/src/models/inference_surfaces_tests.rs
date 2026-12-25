use super::*;

fn gguf_text(template: &str) -> InferenceSurface {
    InferenceSurface::GgufText {
        thinking: ChatTemplateThinking::from_template(template),
    }
}

fn setting(key: &str, value: Value) -> InferenceParamSchema {
    InferenceParamSchema {
        key: key.into(),
        label: key.into(),
        param_type: ParamType::Number,
        default: value,
        description: None,
        constraints: None,
        blank_means: None,
        runtimes: None,
    }
}

fn keys(settings: &[InferenceParamSchema]) -> Vec<&str> {
    settings.iter().map(|entry| entry.key.as_str()).collect()
}

fn thinking_values(surface: InferenceSurface) -> Vec<Value> {
    surface
        .settings()
        .into_iter()
        .find(|entry| entry.key == THINKING_KEY)
        .and_then(|entry| entry.constraints?.allowed_values)
        .unwrap_or_default()
        .into_iter()
        .map(|choice| choice.get("value").cloned().unwrap_or(choice))
        .collect()
}

fn runtime(entry: &InferenceParamSchema, provider: RuntimeProviderId) -> InferenceSettingRuntime {
    entry
        .runtimes
        .as_ref()
        .unwrap()
        .iter()
        .find(|runtime| runtime.provider == provider)
        .unwrap()
        .clone()
}

fn facts<'a>(
    file_format: &'a str,
    model_type: &'a str,
    task: Option<&'a str>,
) -> InferenceSurfaceFacts<'a> {
    InferenceSurfaceFacts {
        file_format,
        model_type,
        subtype: None,
        task,
        thinking: ChatTemplateThinking::NONE,
    }
}

#[test]
fn surfaces_follow_declared_format_type_and_task() {
    assert_eq!(
        InferenceSurface::for_model(&facts("basalt", "llm", None)),
        Some(InferenceSurface::Basalt)
    );
    assert!(matches!(
        InferenceSurface::for_model(&facts("gguf", "llm", None)),
        Some(InferenceSurface::GgufText { .. })
    ));
    // Vision-language GGUFs are chat-served by the same runtimes.
    assert!(matches!(
        InferenceSurface::for_model(&facts("gguf", "vlm", None)),
        Some(InferenceSurface::GgufText { .. })
    ));
    assert_eq!(
        InferenceSurface::for_model(&InferenceSurfaceFacts {
            subtype: Some("dllm"),
            ..facts("gguf", "llm", None)
        }),
        None
    );
    assert_eq!(
        InferenceSurface::for_model(&facts("gguf", "decision", None)),
        Some(InferenceSurface::GgufWithoutSampling)
    );
    assert_eq!(
        InferenceSurface::for_model(&facts("safetensors", "diffusion", Some("text-to-image"))),
        Some(InferenceSurface::TorchImage)
    );
    assert_eq!(
        InferenceSurface::for_model(&facts("safetensors", "video", Some("Text-To-Video"))),
        Some(InferenceSurface::TorchVideo)
    );
    // GGUF diffusion and unclassified packages keep their settings as
    // metadata for other apps.
    assert_eq!(
        InferenceSurface::for_model(&facts("gguf", "diffusion", Some("text-to-image"))),
        None
    );
    assert!(InferenceSurface::GgufWithoutSampling.settings().is_empty());
}

#[test]
fn transformers_text_models_take_the_surface_vllm_and_sglang_serve() {
    for model_type in ["llm", "vlm"] {
        assert_eq!(
            InferenceSurface::for_model(&facts("safetensors", model_type, None)),
            Some(InferenceSurface::TransformersText {
                thinking: ChatTemplateThinking::NONE
            })
        );
    }
    assert_eq!(
        InferenceSurface::for_model(&InferenceSurfaceFacts {
            subtype: Some("dllm"),
            ..facts("safetensors", "llm", None)
        }),
        None
    );
    let qwen3 = InferenceSurface::TransformersText {
        thinking: ChatTemplateThinking::from_template(
            "{%- if enable_thinking is defined and enable_thinking is false %}<think>",
        ),
    };
    assert_eq!(thinking_values(qwen3), vec![json!("none"), json!("on")]);
    let settings = qwen3.settings();
    assert_eq!(
        keys(&settings),
        [
            THINKING_KEY,
            "temperature",
            "top_p",
            "top_k",
            "min_p",
            "repetition_penalty",
            "presence_penalty",
            "frequency_penalty",
            "seed",
            "max_tokens"
        ]
    );
    // Every setting is declared applied on both servers, so the editor
    // shows it as applied.
    for entry in &settings {
        for provider in [RuntimeProviderId::Vllm, RuntimeProviderId::Sglang] {
            assert!(
                runtime(entry, provider).applied,
                "{} on {provider:?}",
                entry.key
            );
        }
        assert_eq!(entry.runtimes.as_ref().unwrap().len(), 2);
    }
    let thinking = settings
        .iter()
        .find(|entry| entry.key == THINKING_KEY)
        .unwrap();
    assert_eq!(
        runtime(thinking, RuntimeProviderId::Vllm).note.as_deref(),
        Some("Chat requests only, through the chat template's thinking variables")
    );
    // A template without thinking controls has no Thinking Level, and says
    // why one is refused.
    let plain = InferenceSurface::TransformersText {
        thinking: ChatTemplateThinking::from_template("{{ messages }}"),
    };
    assert!(!keys(&plain.settings()).contains(&THINKING_KEY));
    assert_eq!(
        plain.withheld(THINKING_KEY),
        Some("this model's chat template has no thinking controls")
    );
}

#[test]
fn vllm_and_sglang_receive_thinking_through_the_chat_template_on_chat_only() {
    for dialect in [GenerationDialect::Vllm, GenerationDialect::Sglang] {
        let body = merged(
            dialect,
            GenerationRoute::Chat,
            &[
                (THINKING_KEY, json!("none")),
                ("temperature", json!(0.6)),
                ("repetition_penalty", json!(1.05)),
                ("max_tokens", json!(128)),
            ],
            json!({"model": "m", "messages": [], "chat_template_kwargs": {"keep": 1}}),
        );
        assert_eq!(
            body,
            json!({
                "model": "m",
                "messages": [],
                "chat_template_kwargs": {"keep": 1, "enable_thinking": false},
                "temperature": 0.6,
                "repetition_penalty": 1.05,
                "max_tokens": 128
            }),
            "{dialect:?}"
        );
        let effort = merged(
            dialect,
            GenerationRoute::Chat,
            &[(THINKING_KEY, json!("high"))],
            json!({"messages": []}),
        );
        assert_eq!(
            effort["chat_template_kwargs"],
            json!({"enable_thinking": true, "reasoning_effort": "high"})
        );
        // Completions have no chat template: thinking is not sent.
        let completion = merged(
            dialect,
            GenerationRoute::Completion,
            &[(THINKING_KEY, json!("on")), ("seed", json!(7))],
            json!({"prompt": "hi"}),
        );
        assert_eq!(
            completion,
            json!({"prompt": "hi", "seed": 7}),
            "{dialect:?}"
        );
    }
}

#[test]
fn a_vllm_or_sglang_caller_choosing_thinking_or_length_itself_wins() {
    for dialect in [GenerationDialect::Vllm, GenerationDialect::Sglang] {
        for request in [
            json!({"reasoning_effort": "low"}),
            json!({"chat_template_kwargs": {"enable_thinking": true}}),
            json!({"chat_template_kwargs": {"reasoning_effort": "medium"}}),
        ] {
            let body = merged(
                dialect,
                GenerationRoute::Chat,
                &[(THINKING_KEY, json!("none"))],
                request.clone(),
            );
            assert_eq!(body, request, "{dialect:?}");
        }
        let body = merged(
            dialect,
            GenerationRoute::Chat,
            &[("max_tokens", json!(64))],
            json!({"max_completion_tokens": 32}),
        );
        assert_eq!(body, json!({"max_completion_tokens": 32}));
    }
}

#[test]
fn transformers_settings_stop_where_vllm_and_sglang_refuse() {
    let surface = InferenceSurface::TransformersText {
        thinking: ChatTemplateThinking::NONE,
    };
    // vLLM refuses a temperature above 2; SGLang a repetition penalty above 2.
    assert!(surface.takes_value("temperature", &json!(2.0)));
    assert!(!surface.takes_value("temperature", &json!(2.5)));
    assert!(surface.takes_value("repetition_penalty", &json!(2.0)));
    assert!(!surface.takes_value("repetition_penalty", &json!(2.5)));
    assert!(!surface.takes_value("repetition_penalty", &json!(0.0)));
    // Basalt keeps its own range.
    assert!(InferenceSurface::Basalt.takes_value("repetition_penalty", &json!(2.5)));
}

#[test]
fn each_servers_own_thinking_fields_count_as_the_callers_choice() {
    for (dialect, request) in [
        (
            GenerationDialect::Vllm,
            json!({"thinking_token_budget": 128}),
        ),
        (
            GenerationDialect::Vllm,
            json!({"chat_template_kwargs": {"thinking": true}}),
        ),
        (GenerationDialect::Sglang, json!({"thinking": "enabled"})),
        (
            GenerationDialect::Sglang,
            json!({"reasoning": {"effort": "none"}}),
        ),
        (
            GenerationDialect::Sglang,
            json!({"reasoning": {"reasoning_effort": "low"}}),
        ),
        (
            GenerationDialect::Sglang,
            json!({"reasoning": {"enabled": true}}),
        ),
        (
            GenerationDialect::Sglang,
            json!({"reasoning": {"enable": "yes"}}),
        ),
        (
            GenerationDialect::Sglang,
            json!({"chat_template_kwargs": {"thinking": false}}),
        ),
    ] {
        let body = merged(
            dialect,
            GenerationRoute::Chat,
            &[(THINKING_KEY, json!("none"))],
            request.clone(),
        );
        assert_eq!(body, request, "{dialect:?}");
    }
}

#[test]
fn an_import_placeholder_under_another_name_is_not_kept_for_other_apps() {
    let surface = InferenceSurface::TransformersText {
        thinking: ChatTemplateThinking::NONE,
    };
    let stored = saved(&[("repeat_penalty", json!(1.1))]);
    // Before settings were applied, 1.1 was what import wrote everywhere.
    assert!(surface
        .stored_for_other_apps(Some(&stored), None)
        .is_empty());
    // A value someone chose, or one saved at the current revision, stays.
    let chosen = saved(&[("repeat_penalty", json!(1.3))]);
    assert_eq!(surface.stored_for_other_apps(Some(&chosen), None).len(), 1);
    assert_eq!(
        surface
            .stored_for_other_apps(Some(&stored), Some(INFERENCE_SETTINGS_REVISION))
            .len(),
        1
    );
}

#[test]
fn sglang_receives_minus_one_for_a_saved_top_k_of_every_token() {
    let surface = InferenceSurface::TransformersText {
        thinking: ChatTemplateThinking::NONE,
    };
    assert!(surface.takes_value("top_k", &json!(-1)));
    assert!(!surface.takes_value("top_k", &json!(-2)));
    for (dialect, sent) in [
        (GenerationDialect::Vllm, json!(0)),
        (GenerationDialect::Sglang, json!(-1)),
    ] {
        let body = merged(
            dialect,
            GenerationRoute::Chat,
            &[("top_k", json!(0))],
            json!({}),
        );
        assert_eq!(body["top_k"], sent, "{dialect:?}");
    }
    let body = merged(
        GenerationDialect::Sglang,
        GenerationRoute::Chat,
        &[("top_k", json!(20))],
        json!({}),
    );
    assert_eq!(body["top_k"], 20);
}

#[test]
fn thinking_level_is_offered_only_for_controls_the_template_reads() {
    assert!(!keys(&gguf_text("{{ messages }}").settings()).contains(&THINKING_KEY));
    assert_eq!(
        thinking_values(gguf_text("{%- if enable_thinking %}")),
        vec![json!("none"), json!("on")]
    );
    assert_eq!(
        thinking_values(gguf_text("{{ reasoning_effort }}")),
        vec![json!("low"), json!("medium"), json!("high")]
    );
    assert_eq!(
        thinking_values(gguf_text("{{ reasoning_effort }} {{ enable_thinking }}")),
        vec![json!("none"), json!("low"), json!("medium"), json!("high")]
    );
}

#[test]
fn gguf_text_surface_declares_how_each_runtime_applies_a_setting() {
    let settings = gguf_text("{{ enable_thinking }}").settings();
    assert_eq!(
        keys(&settings),
        vec![
            THINKING_KEY,
            "temperature",
            "top_p",
            "top_k",
            "min_p",
            "repeat_penalty",
            "presence_penalty",
            "frequency_penalty",
            "seed",
            "max_tokens",
        ]
    );
    for entry in &settings {
        assert!(entry.default.is_null(), "{} defaults to blank", entry.key);
        assert_eq!(entry.blank_means.as_deref(), Some(BLANK_MEANS_DEFAULT));
        assert!(runtime(entry, RuntimeProviderId::LlamaCpp).applied);
        // Strata's OpenAI-compatible server takes every GGUF text setting.
        let strata = runtime(entry, RuntimeProviderId::Strata);
        assert!(strata.applied, "{}", entry.key);
        assert_eq!(
            strata.note,
            runtime(entry, RuntimeProviderId::LlamaCpp).note,
            "{} reaches Strata as it reaches llama.cpp",
            entry.key
        );
        let ollama = runtime(entry, RuntimeProviderId::Ollama);
        let ollama_refuses = matches!(entry.key.as_str(), "top_k" | "min_p" | "repeat_penalty");
        assert_eq!(ollama.applied, !ollama_refuses, "{}", entry.key);
        if ollama_refuses {
            assert_eq!(
                ollama.refusal,
                Some(InferenceSettingRefusal::NotAcceptedByRuntime)
            );
            assert!(ollama.note.is_some());
        }
    }
}

#[test]
fn legacy_import_placeholders_read_as_blank_and_saved_values_survive() {
    let surface = gguf_text("");
    let stored = vec![
        setting("gpu_layers", json!(-1)),
        setting("context_length", json!(8192)),
        setting("temperature", json!(0.7)),
        setting("top_p", json!(0.95)),
        setting("top_k", json!(40)),
        setting("repeat_penalty", json!(1.1)),
        setting("seed", json!(-1)),
    ];
    let read = surface.read_stored(Some(&stored), None);
    assert!(!keys(&read).contains(&"gpu_layers"));
    let value = |key: &str| {
        read.iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .default
            .clone()
    };
    assert_eq!(value("temperature"), Value::Null);
    assert_eq!(value("top_k"), Value::Null);
    assert_eq!(value("seed"), Value::Null);
    // A value that is not the placeholder was a choice.
    assert_eq!(value("top_p"), json!(0.95));

    // At the current revision every stored value is a choice.
    let read = surface.read_stored(Some(&stored), Some(INFERENCE_SETTINGS_REVISION));
    let value = |key: &str| {
        read.iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .default
            .clone()
    };
    assert_eq!(value("temperature"), json!(0.7));
    // A stored value outside the surface's range is not applied.
    assert_eq!(value("seed"), Value::Null);

    // Basalt values were always choices.
    let basalt =
        InferenceSurface::Basalt.read_stored(Some(&[setting("temperature", json!(0.7))]), None);
    assert_eq!(basalt[1].key, "temperature");
    assert_eq!(basalt[1].default, json!(0.7));

    // Video models imported as diffusion before reclassification carry the
    // diffusion placeholders; they are not choices either.
    let video = InferenceSurface::TorchVideo.read_stored(
        Some(&[
            setting("num_inference_steps", json!(20)),
            setting("guidance_scale", json!(7.0)),
        ]),
        None,
    );
    assert!(video.iter().all(|entry| entry.default.is_null()));
}

#[test]
fn validation_refuses_unknown_duplicate_and_out_of_range_values_with_reasons() {
    let surface = gguf_text("{{ enable_thinking }}");
    let error = surface
        .validate(vec![setting("gpu_layers", json!(10))])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("gpu_layers") && error.contains("do not take it"),
        "{error}"
    );
    let error = surface
        .validate(vec![
            setting("temperature", json!(1)),
            setting("temperature", json!(1)),
        ])
        .unwrap_err()
        .to_string();
    assert!(error.contains("more than once"), "{error}");
    let error = surface
        .validate(vec![setting("top_p", json!(0))])
        .unwrap_err()
        .to_string();
    assert!(error.contains("outside the allowed range"), "{error}");
    let error = surface
        .validate(vec![setting("top_k", json!(1.5))])
        .unwrap_err()
        .to_string();
    assert!(error.contains("whole number"), "{error}");
    let error = surface
        .validate(vec![setting(THINKING_KEY, json!("high"))])
        .unwrap_err()
        .to_string();
    assert!(error.contains("levels this model offers"), "{error}");

    let saved = surface
        .validate(vec![
            setting(THINKING_KEY, json!("none")),
            setting("min_p", json!(0.05)),
            setting("seed", Value::Null),
        ])
        .unwrap();
    assert_eq!(saved.len(), surface.settings().len());
    let value = |key: &str| {
        saved
            .iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .default
            .clone()
    };
    assert_eq!(value(THINKING_KEY), json!("none"));
    assert_eq!(value("min_p"), json!(0.05));
    assert_eq!(value("seed"), Value::Null);
    assert!(persisted_form(saved)
        .iter()
        .all(|entry| entry.runtimes.is_none()));
}

#[test]
fn basalt_accepts_xhigh_as_max_and_keeps_its_ranges() {
    let saved = InferenceSurface::Basalt
        .validate(vec![
            setting(THINKING_KEY, json!("xhigh")),
            setting("seed", json!(-5)),
            setting("top_k", json!(-1)),
        ])
        .unwrap();
    assert_eq!(saved[0].default, json!("max"));
    assert!(InferenceSurface::Basalt
        .validate(vec![setting("temperature", json!(2.5))])
        .is_err());
    assert!(InferenceSurface::Basalt
        .validate(vec![setting("repetition_penalty", json!(0))])
        .is_err());
}

fn saved(values: &[(&str, Value)]) -> Vec<InferenceParamSchema> {
    values
        .iter()
        .map(|(key, value)| setting(key, value.clone()))
        .collect()
}

fn merged(
    dialect: GenerationDialect,
    route: GenerationRoute,
    values: &[(&str, Value)],
    request: Value,
) -> Value {
    let mut body = request.as_object().unwrap().clone();
    apply_saved_generation_settings(dialect, route, &saved(values), &mut body);
    Value::Object(body)
}

#[test]
fn llama_cpp_receives_saved_sampling_and_thinking_through_the_chat_template() {
    let body = merged(
        GenerationDialect::LlamaCpp,
        GenerationRoute::Chat,
        &[
            (THINKING_KEY, json!("high")),
            ("temperature", json!(0.3)),
            ("min_p", json!(0.05)),
            ("repeat_penalty", json!(1.2)),
            ("top_k", Value::Null),
            ("max_tokens", json!(512)),
        ],
        json!({"model": "m", "messages": [], "chat_template_kwargs": {"keep": 1}}),
    );
    assert_eq!(
        body,
        json!({
            "model": "m",
            "messages": [],
            "chat_template_kwargs": {"keep": 1, "enable_thinking": true, "reasoning_effort": "high"},
            "temperature": 0.3,
            "min_p": 0.05,
            "repeat_penalty": 1.2,
            "max_tokens": 512
        })
    );

    let off = merged(
        GenerationDialect::LlamaCpp,
        GenerationRoute::Chat,
        &[(THINKING_KEY, json!("none"))],
        json!({}),
    );
    assert_eq!(
        off,
        json!({"chat_template_kwargs": {"enable_thinking": false}})
    );

    // Raw completions have no chat template: thinking is not sent there.
    let completion = merged(
        GenerationDialect::LlamaCpp,
        GenerationRoute::Completion,
        &[(THINKING_KEY, json!("on")), ("seed", json!(7))],
        json!({"prompt": "x"}),
    );
    assert_eq!(completion, json!({"prompt": "x", "seed": 7}));
}

#[test]
fn explicit_request_values_win_under_every_name_the_runtime_reads() {
    let values = [
        (THINKING_KEY, json!("high")),
        ("temperature", json!(0.3)),
        ("repeat_penalty", json!(1.2)),
        ("max_tokens", json!(512)),
    ];
    let request = json!({
        "temperature": 0,
        "repetition_penalty": 1.0,
        "n_predict": 16,
        "chat_template_kwargs": {"enable_thinking": false}
    });
    let body = merged(
        GenerationDialect::LlamaCpp,
        GenerationRoute::Chat,
        &values,
        request.clone(),
    );
    assert_eq!(body, request);

    // An explicit null is not a choice: the saved value applies, and a null
    // template-variable object takes the saved thinking level.
    let body = merged(
        GenerationDialect::LlamaCpp,
        GenerationRoute::Chat,
        &[("temperature", json!(0.3)), (THINKING_KEY, json!("none"))],
        json!({"temperature": null, "chat_template_kwargs": null}),
    );
    assert_eq!(
        body,
        json!({"temperature": 0.3, "chat_template_kwargs": {"enable_thinking": false}})
    );
}

#[test]
fn only_names_the_runtime_reads_count_as_explicit() {
    // Ollama's OpenAI endpoint reads neither n_predict nor think: the saved
    // values still apply beside them.
    let body = merged(
        GenerationDialect::Ollama { thinks: true },
        GenerationRoute::Chat,
        &[("max_tokens", json!(64)), (THINKING_KEY, json!("high"))],
        json!({"n_predict": 16, "think": false}),
    );
    assert_eq!(
        body,
        json!({"n_predict": 16, "think": false, "max_tokens": 64, "reasoning_effort": "high"})
    );
    // Ollama reads reasoning.effort for the thinking level.
    let body = merged(
        GenerationDialect::Ollama { thinks: true },
        GenerationRoute::Chat,
        &[(THINKING_KEY, json!("high"))],
        json!({"reasoning": {"effort": "low"}}),
    );
    assert_eq!(body, json!({"reasoning": {"effort": "low"}}));
    // Basalt reads repetition_penalty only under its own name.
    let body = merged(
        GenerationDialect::Basalt,
        GenerationRoute::Chat,
        &[("repetition_penalty", json!(1.1)), ("max_tokens", json!(8))],
        json!({"repeat_penalty": 1.0, "n_predict": 4}),
    );
    assert_eq!(
        body,
        json!({"repeat_penalty": 1.0, "n_predict": 4, "repetition_penalty": 1.1, "max_tokens": 8})
    );
}

#[test]
fn ollama_gets_thinking_levels_only_for_a_model_it_reports_as_thinking() {
    let level = |thinks: bool, saved: &str| {
        merged(
            GenerationDialect::Ollama { thinks },
            GenerationRoute::Chat,
            &[(THINKING_KEY, json!(saved))],
            json!({}),
        )
    };
    assert_eq!(level(false, "high"), json!({}));
    assert_eq!(level(false, "on"), json!({}));
    // Ollama has no plain "on": the model's own default applies.
    assert_eq!(level(true, "on"), json!({}));
    // Off is always accepted: Ollama refuses only a request to think.
    assert_eq!(level(false, "none"), json!({"reasoning_effort": "none"}));
    assert_eq!(level(true, "low"), json!({"reasoning_effort": "low"}));
}

#[test]
fn ollama_receives_only_fields_its_openai_endpoint_takes() {
    let body = merged(
        GenerationDialect::Ollama { thinks: true },
        GenerationRoute::Chat,
        &[
            (THINKING_KEY, json!("high")),
            ("temperature", json!(0.3)),
            ("top_k", json!(20)),
            ("min_p", json!(0.05)),
            ("repeat_penalty", json!(1.2)),
            ("presence_penalty", json!(0.5)),
            ("seed", json!(3)),
        ],
        json!({"messages": []}),
    );
    assert_eq!(
        body,
        json!({
            "messages": [],
            "reasoning_effort": "high",
            "temperature": 0.3,
            "presence_penalty": 0.5,
            "seed": 3
        })
    );
    let off = merged(
        GenerationDialect::Ollama { thinks: true },
        GenerationRoute::Chat,
        &[(THINKING_KEY, json!("none"))],
        json!({}),
    );
    assert_eq!(off, json!({"reasoning_effort": "none"}));
}

#[test]
fn strata_receives_saved_sampling_and_thinking_through_the_chat_template() {
    let body = merged(
        GenerationDialect::Strata,
        GenerationRoute::Chat,
        &[
            (THINKING_KEY, json!("low")),
            ("temperature", json!(0.3)),
            ("top_k", json!(20)),
            ("min_p", json!(0.05)),
            ("repeat_penalty", json!(1.2)),
            ("seed", json!(9)),
            ("max_tokens", json!(512)),
        ],
        json!({"messages": [], "chat_template_kwargs": {"preserve_thinking": true}}),
    );
    assert_eq!(
        body,
        json!({
            "messages": [],
            "chat_template_kwargs": {
                "preserve_thinking": true,
                "enable_thinking": true,
                "reasoning_effort": "low"
            },
            "temperature": 0.3,
            "top_k": 20,
            "min_p": 0.05,
            "repeat_penalty": 1.2,
            "seed": 9,
            "max_tokens": 512
        })
    );
    let level = |saved: &str| {
        merged(
            GenerationDialect::Strata,
            GenerationRoute::Chat,
            &[(THINKING_KEY, json!(saved))],
            json!({}),
        )
    };
    // Strata turns thinking off for `enable_thinking: false`, whatever its
    // run configuration's default level.
    assert_eq!(
        level("none"),
        json!({"chat_template_kwargs": {"enable_thinking": false}})
    );
    // Strata has no plain "on" level word; `enable_thinking: true` keeps its
    // configured default level from applying, so the template thinks.
    assert_eq!(
        level("on"),
        json!({"chat_template_kwargs": {"enable_thinking": true}})
    );
}

#[test]
fn strata_explicit_values_win_under_every_name_it_reads() {
    let values = [
        (THINKING_KEY, json!("none")),
        ("repeat_penalty", json!(1.2)),
        ("max_tokens", json!(512)),
    ];
    for request in [
        json!({"reasoning_effort": "high"}),
        json!({"reasoning": {"effort": "high"}}),
        json!({"reasoning_budget_tokens": 256}),
        json!({"thinking_token_budget": 256}),
        json!({"thinking_budget": 256}),
        json!({"thinking_budget_tokens": 256}),
        json!({"chat_template_kwargs": {"enable_thinking": true}}),
        json!({"chat_template_kwargs": {"reasoning_effort": "high"}}),
        json!({"chat_template_kwargs": {"thinking_mode": "high"}}),
    ] {
        let body = merged(
            GenerationDialect::Strata,
            GenerationRoute::Chat,
            &[values[0].clone()],
            request.clone(),
        );
        assert_eq!(body, request, "the request chose its own thinking");
    }
    let request = json!({"repetition_penalty": 1.0, "max_completion_tokens": 16});
    let body = merged(
        GenerationDialect::Strata,
        GenerationRoute::Chat,
        &values[1..],
        request.clone(),
    );
    assert_eq!(body, request);
    // Strata reads neither n_predict nor think: the saved values still apply.
    let body = merged(
        GenerationDialect::Strata,
        GenerationRoute::Chat,
        &values,
        json!({"n_predict": 16, "think": true}),
    );
    assert_eq!(
        body,
        json!({
            "n_predict": 16,
            "think": true,
            "chat_template_kwargs": {"enable_thinking": false},
            "repeat_penalty": 1.2,
            "max_tokens": 512
        })
    );
}

#[test]
fn basalt_receives_its_saved_settings_unchanged() {
    let body = merged(
        GenerationDialect::Basalt,
        GenerationRoute::Chat,
        &[
            (THINKING_KEY, json!("max")),
            ("repetition_penalty", json!(1.1)),
            ("max_tokens", json!(4096)),
        ],
        json!({"reasoning": {"enabled": false}, "max_completion_tokens": 5}),
    );
    assert_eq!(
        body,
        json!({
            "reasoning": {"enabled": false},
            "max_completion_tokens": 5,
            "repetition_penalty": 1.1
        })
    );
}
