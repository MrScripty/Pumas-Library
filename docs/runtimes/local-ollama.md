# Local Ollama was removed

Pumas v0.10.0 no longer installs, starts, stops or serves through an Ollama on this computer. [Ollama Cloud](../../launcher-data/plugins/ollama-cloud.json) stays, as one of the cloud model providers. The decision is in [ADR 0018](../adr/0018-remote-providers-access-policy.md).

## After an upgrade from v0.9.0

The app says this once. **Library maintenance** then shows what the install still has, under **Local Ollama**:

- **Models that ran on Ollama.** Each gets a llama.cpp proposal that keeps the name clients call it by, or the reason llama.cpp cannot run it and the engines that can. Nothing moves until you choose **Use llama.cpp**. The proposal can use a llama.cpp preset you have or create one.
- **Old Ollama presets.** They stay listed there and cannot start. Delete them when you no longer need them.
- **Ollama versions Pumas installed**, in the `ollama-versions` folder beside `launcher-data`. Pumas shows the size and removes them only when you ask.
- **Ollama's own models**, in `~/.ollama/models` or `OLLAMA_MODELS`. Pumas shows the path and size, and never changes them.

Your library is not changed. The model files Ollama used are still there, and every engine that can run them is offered.

If an older Pumas started an Ollama that is still running, the first v0.10.0 start stops it. Pumas does this only when its own launch record matches the running process. It never stops an Ollama you started.

## Your own Ollama

You can keep using an Ollama you installed yourself; Pumas leaves it alone. Pumas cannot add it as an external server. External presets exist only for llama.cpp's router, whose `/models/load` and `/models/unload` requests Ollama does not answer. Point your client at Ollama's own address, usually `http://127.0.0.1:11434/v1`, for the models it serves. Point it at Pumas's `/v1` address for the rest.

## For API clients

- `is_ollama_running`, `launch_ollama`, `stop_ollama` and the `ollama_*` methods still exist for this release. They refuse, and the error gives the reason.
- A preset, route or serve request with `provider: "ollama"` is refused with the same reason. `ollama_running` in `get_status` is always false.
- `get_local_ollama_removal` returns what the app shows. `accept_local_ollama_proposal` moves one model to llama.cpp, `remove_local_ollama_versions` deletes the versions Pumas installed and needs `confirm: true`, and `acknowledge_local_ollama_removal` marks the notice as read.
