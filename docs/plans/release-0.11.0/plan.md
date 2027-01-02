# Pumas Library v0.11.0: plan

Approved by MrScripty on 2 January 2027, with more rights for agents in part 2 than first proposed.

## In short

v0.11.0 makes Pumas work well on more computers and for more kinds of apps:

1. **Graphics cards and shared memory beyond NVIDIA:** Apple, AMD, then Intel.
2. **MCP:** coding agents can find, get, check and use models through Pumas, paid cloud models included, and change its settings.
3. **MLX:** Apple's own engine for Macs.
4. **Torch text:** text models that run on Torch work in Pumas's endpoint, and answers appear word by word.

Parts 1, 2 and 4 can start at the same time. MLX waits for the Apple step of part 1.

Fixes go into v0.10.1 and are merged into v0.11.0 as they land. Neither release waits for the other.

## 1. Graphics cards and memory

**Today** Pumas reads memory only from NVIDIA cards. On a Mac or an AMD computer, "will it fit" is a guess, and on computers with shared memory there is no right answer at all.

The design exists: [ADR 0015](../../adr/0015-accelerators-and-memory-topology.md), written with your answers of 14 December. It is accepted with this plan, in this order:

| Step | What you get |
|---|---|
| 1a. Foundation | One report of every device and its memory. NVIDIA moves onto it with no change in behaviour. Your computer's Intel graphics and NPU show up, with the reason why the NPU can't be used. |
| 1b. Apple Silicon | A real fit on shared memory, which is never counted twice. |
| 1c. AMD | Ryzen AI computers with shared memory first, then separate AMD cards. |
| 1d. Intel | Arc and built-in graphics. |

**What changes for users:** some saved settings will behave differently. For example, "CPU only" will really keep every engine off the graphics card. The ADR lists these changes, and they go into the release notes.

## 2. MCP server and agent skill

**Today** an agent must know Pumas's internal calls. The simpler calls that an MCP server needs (find, get, make sure it's there, check, let go) already exist. The [brief](../../brief/agent-interaction-mcp.md) describes the direction.

- **Tools that only look:** what this computer can do, find a model, a model's status and details, lists of models and libraries, and the settings with their current values.
- **Tools that do something:** get a model, use a model (on this computer or in the cloud), and change a setting.
- **How it runs:** the agent's app starts a small program that talks to your running Pumas. It opens no new network port.

**You decide what agents may do.** Pumas gets one place with a switch for each of these. Each is off at first:

| Switch | What it allows |
|---|---|
| Get models | Start downloads into your library. |
| Change settings | Change Pumas's settings. Each change is listed with the old value, so you can put it back. |
| Use paid cloud models | Send requests that cost money, up to a spending limit that you set for agents. Without a limit, Pumas refuses them. The Usage page shows what agents spent. |

While a switch is off, the agent is told which one it is and that only you can turn it on.

**What agents can never do:**

- delete models;
- read or change keys;
- change their own switches or any spending limit;
- open Pumas to the network, or share models with others.

Keys, switches, limits and network access decide who may use your computer and your money, so they stay with you.

**Needed first:** the existing calls can only download models that are a single file. Models made of a whole folder must work too, or agents will fail on most Torch models.

**Included:** a skill that teaches agents how to use it.

## 3. MLX for Macs

MLX becomes an engine like vLLM, described by a plugin file as in [ADR 0014](../../adr/0014-inference-backend-plugin-system.md). Pumas already recognises MLX models but can't run them. The first version covers text chat.

## 4. Torch text

**Today** Pumas's endpoint offers Torch for pictures, video, speech, embeddings and reranking, but not for text. Only apps that talk to the Torch server directly get text, and only once the whole answer is finished.

This adds Torch text to the endpoint like any other engine: chat and completions, streaming, cancelling, and token counts on the Usage page. Correct token counts in the Torch server itself come with v0.10.1 ([#552](https://github.com/MrScripty/Pumas-Library/issues/552)).

## If there is room

- Importing a model from a plain HTTPS link, and from ModelScope.
- Connecting other servers you already run, such as LM Studio. Today that works only for your own llama.cpp server.
- Advice on what to move or delete when a drive gets full.
- Bringing the outdated plan documents up to date.

## Not in v0.11.0

- **Several computers working as one** (finding each other, sharing models). It needs its own design for identity and trust.
- **Linux on ARM** (DGX Spark, Jetson). It needs another set of release files.
- **Chinese accelerators.** They come after Intel in your order.
- **Recommending an engine and model for a computer.** It needs part 1 first, so it suits v0.12.0.
- **Signed installers.** They need paid certificates from Apple and for Windows.

## How it is tested

Only an NVIDIA card and Intel's built-in graphics are in your computer. Everything else is tested with recorded output of the vendors' tools, and on GitHub's Macs. Those Macs can't reliably run a model on the graphics chip.

So Apple, AMD and MLX would ship without anyone having run a model on real hardware, unless we find testers. The release notes will say so.

## Decisions

Made by MrScripty on 2 January 2027:

1. The content and order are as above.
2. Agents may get models, change settings and use paid cloud models through MCP. Downloads are off until they are turned on in Pumas. The other two switches, the spending limit and the list of what agents can never do were added when this was written down, and can still be changed.
3. Apple, AMD and MLX support may ship without a test on real hardware, and the release notes say so. A test by someone with a Mac or an AMD computer would be worth a lot.
