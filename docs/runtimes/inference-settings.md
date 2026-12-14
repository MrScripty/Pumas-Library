# Saved inference settings

Pumas saves per-model inference settings and merges them into the requests it serves. A value the request sets always wins. A blank saved value leaves the runtime's or model's own default.

To edit a model's settings, Ctrl+click the model name and open **Inference**. Each setting lists the runtimes that receive it. When a runtime does not receive a setting, the editor gives the reason.

## Settings by runtime

| Model | Runtime | Settings Pumas sends |
| --- | --- | --- |
| GGUF text model | llama.cpp | Thinking Level, temperature, top P, top K, min P, repeat penalty, presence penalty, frequency penalty, seed, maximum output tokens |
| GGUF text model | Ollama | Thinking Level, temperature, top P, presence penalty, frequency penalty, seed, maximum output tokens |
| Basalt pack | Basalt | Thinking Level, temperature, top P, top K, min P, repetition penalty, presence penalty, frequency penalty, seed, maximum output tokens |
| Diffusers text-to-image | Torch | Inference steps, guidance scale, seed |
| Diffusers video | Torch | Inference steps, guidance scale, seed, frame rate |

Ollama's OpenAI-compatible endpoint, which Pumas uses, has no fields for top K, min P or repeat penalty, so Pumas does not send them to Ollama.

GPU layers and context length are load settings. Set them when you serve the model, not here.

Pumas sends no saved settings for embedding, reranking or decision models.

Settings on other models are stored for other apps, and Pumas does not apply them. Those apps may add their own settings.

## Thinking Level

Pumas offers a Thinking Level only for a model whose GGUF chat template reads `enable_thinking` or `reasoning_effort`. The template's variables decide the choices:

- With `enable_thinking`, the choices are Off and On.
- With `reasoning_effort`, the choices are Low, Medium and High.
- With both, the choices are Off, Low, Medium and High.

| Level | llama.cpp (chat) | Ollama (chat) |
| --- | --- | --- |
| Off | `chat_template_kwargs.enable_thinking: false` | `reasoning_effort: "none"` |
| On | `chat_template_kwargs.enable_thinking: true` | `reasoning_effort: "medium"` |
| Low, Medium, High | `chat_template_kwargs.enable_thinking: true` plus `chat_template_kwargs.reasoning_effort` | `reasoning_effort` at that level |

Pumas sends the Thinking Level on chat requests only. Raw completions have no chat template. Ollama drops the level for models it does not report as thinking models.

## API

`get_inference_settings` returns `inference_settings` and `applied_by_pumas`. When Pumas applies the settings, each setting carries:

- `blank_means`: what a blank value means.
- `runtimes`: how each runtime treats a saved value. Each entry has `provider` and `applied`, plus a `refusal` code and a `note` when the runtime does not receive the setting.

`update_inference_settings` refuses a setting the model's runtimes do not take, a duplicate setting, or a value outside the setting's range or choices. Each refusal names the setting and gives the reason. If the loaded Torch image pipeline takes no guidance scale, an image request with a saved guidance scale is refused with `unsupported_option`.

Settings saved before Pumas applied them may still hold the values import used to fill in. Pumas reads those as blank, so applying saved settings does not change what those models already do. Values you save from now on apply as saved.
