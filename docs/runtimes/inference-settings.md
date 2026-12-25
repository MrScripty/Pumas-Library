# Saved inference settings

Pumas saves per-model inference settings and merges them into the requests it serves. A value the request sets always wins. A blank saved value leaves the runtime's or model's own default.

To edit a model's settings, Ctrl+click the model name and open **Inference**. Each setting lists the runtimes that receive it. When a runtime does not receive a setting, the editor gives the reason.

## Settings by runtime

| Model | Runtime | Settings Pumas sends |
| --- | --- | --- |
| GGUF text or vision-language model | llama.cpp | Thinking Level, temperature, top P, top K, min P, repeat penalty, presence penalty, frequency penalty, seed, maximum output tokens |
| GGUF text or vision-language model | Ollama | Thinking Level, temperature, top P, presence penalty, frequency penalty, seed, maximum output tokens |
| GGUF text or vision-language model | Strata | Thinking Level, temperature, top P, top K, min P, repeat penalty, presence penalty, frequency penalty, seed, maximum output tokens |
| Transformers (safetensors) text or vision-language model | vLLM, SGLang | Thinking Level, temperature (at most 2), top P, top K, min P, repetition penalty (at most 2), presence penalty, frequency penalty, seed, maximum output tokens |
| Basalt pack | Basalt | Thinking Level, temperature, top P, top K, min P, repetition penalty, presence penalty, frequency penalty, seed, maximum output tokens |
| Diffusers text-to-image | Torch | Inference steps, guidance scale, seed |
| Diffusers video | Torch | Inference steps, guidance scale, seed, frame rate |

Ollama's OpenAI-compatible endpoint, which Pumas uses, has no fields for top K, min P or repeat penalty, so Pumas does not send them to Ollama.

vLLM refuses a temperature above 2 and SGLang a repetition penalty above 2, so the Transformers settings stop there. SGLang takes -1, not 0, for a top K of every token: a saved 0 is sent to it as -1.

GPU layers and context length are load settings. Set them when you serve the model, not here.

Pumas sends no saved settings for embedding, reranking or decision models; their settings are stored for other apps, like those below.

Settings on other models are stored for other apps, and Pumas does not apply them. Those apps may add their own settings.

## Thinking Level

Pumas offers a Thinking Level only for a model whose chat template reads `enable_thinking` or `reasoning_effort`: the template in a GGUF, or the one in a Transformers package's own files, the first of `chat_template.jinja` (with `additional_chat_templates/`), `chat_template.json` and `tokenizer_config.json`, as vLLM and SGLang render it. The template's variables decide the choices:

- With `enable_thinking`, the choices are Off and On.
- With `reasoning_effort`, the choices are Low, Medium and High.
- With both, the choices are Off, Low, Medium and High.

| Level | llama.cpp, Strata, vLLM, SGLang (chat) | Ollama (chat) |
| --- | --- | --- |
| Off | `chat_template_kwargs.enable_thinking: false` | `reasoning_effort: "none"` |
| On | `chat_template_kwargs.enable_thinking: true` | Not sent; the model's own default applies |
| Low, Medium, High | `chat_template_kwargs.enable_thinking: true` plus `chat_template_kwargs.reasoning_effort` | `reasoning_effort` at that level |

A request that states its own thinking wins on every runtime: `reasoning_effort` or the template's own variables, and also `thinking_token_budget` on vLLM, and `thinking` or a `reasoning` object (`effort`, `enabled`) on SGLang.

Strata reads On as "think at the template's own default", so its configured default level does not override a saved On. A request's own level wins under every name Strata reads for it: `reasoning_effort`, `reasoning.effort`, a thinking budget (`reasoning_budget_tokens`, `thinking_token_budget`, `thinking_budget`, `thinking_budget_tokens`) and the `chat_template_kwargs` variables. Likewise `max_completion_tokens` wins over the saved maximum output tokens, and `repetition_penalty` over the saved repeat penalty.

Pumas sends the Thinking Level on chat requests only. Raw completions have no chat template. Ollama has no plain "on" value, and some Ollama versions refuse an effort level for a model without effort levels, so Pumas does not send On to Ollama. Ollama also refuses a thinking effort for a model it does not report as thinking. So for Low, Medium or High, Pumas asks Ollama for the model's capabilities and sends the level only when they include `thinking`, unless the request states its own level. An older Ollama (such as 0.15) may still refuse an effort level for a thinking model whose Ollama renderer takes none; that request fails with Ollama's 400 and its reason. Choosing On or Off for that model avoids it.

Pumas reads the template's thinking variables again whenever the GGUF file, or a Transformers package's template file, changes; for a Transformers package that includes a change of its permissions. A template that could not be read is read again on the next request. The editor and every request use the same reading. If the template cannot be read, the editor shows the reason and a save is refused with it (a validation error, `-32005`). Requests still get the other saved values but no Thinking Level.

## API

`get_inference_settings` returns `inference_settings` and `applied_by_pumas`. When Pumas applies the settings, each setting carries:

- `blank_means`: what a blank value means.
- `runtimes`: how each runtime treats a saved value. Each entry has `provider` and `applied`, plus a `refusal` code and a `note` when the runtime does not receive the setting.

`update_inference_settings` accepts settings as `get_inference_settings` returns them; it ignores `blank_means` and `runtimes`. It refuses a duplicate setting or a value outside the setting's range or choices. Each refusal names the setting and gives the reason. A setting the model's runtimes do not take, such as `gpu_layers`, is stored for other apps and never applied. `get_inference_settings` lists it after the applied settings, with no `blank_means` and every runtime marked as not receiving it. A save replaces only the settings it submits: other stored values are kept as they are. An empty list clears the applied settings and keeps those stored for other apps. A setting for other apps submitted with a null value is removed; the editor's remove control does this. A Thinking Level on a model whose template has no thinking controls is refused when a save changes it; a stored level saved back unchanged is kept. The first save that chooses a value drops the placeholders import wrote, since they were never choices.

If the loaded Torch pipeline takes no guidance scale, a request that uses a saved guidance scale is refused with the reason. Image requests get `unsupported_option`; video requests get `invalid_request`. A Torch runtime started before saved steps and guidance existed does not advertise `image_sampling`. An image request with saved or stated steps or guidance is then refused with `runtime_outdated` until the runtime restarts.

Settings saved before Pumas applied them may still hold the values import used to fill in: temperature 0.7, top P 0.9, top K 40, repeat penalty 1.1, seed -1, 20 inference steps and guidance scale 7. Pumas reads those as blank. Any other value stored on those models was never sent before; it is sent now. That includes Transformers text models, whose stored values now reach vLLM and SGLang. A placeholder under a name a model's settings do not use, such as the repeat penalty import wrote on Transformers models, is not listed and a save drops it. A stored value a setting cannot take is shown blank and logged at debug level. A save that leaves that setting blank keeps the stored value; saving a value replaces it. Values you save from now on apply as saved.
