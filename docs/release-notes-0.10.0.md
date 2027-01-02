# Pumas Library v0.10.0

Pumas Library 0.10.0 adds cloud models with budgets, library drives that each open
as a complete library, a formatted view of model cards, and masks for image
editing. It includes all fixes of 0.9.1.

> **Before you update:** the first time 0.10.0 opens your library, it completes
> the models that 0.9.x moved to other drives. This happens by itself and works
> forward only: 0.9.x then refuses to open the library. Pumas saves the old
> database first.
>
> **Local Ollama is gone.** llama.cpp runs the GGUF models in your library, and
> Ollama is now available as a cloud provider.

## What's new

### Cloud models

- **Six providers:** OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama Cloud and
  Community Tokens. Nothing is contacted until you accept a provider's notice and
  turn it on. API keys are kept in the system's keychain.
- **Find the right model.** Show only free models, filter by what a model takes or
  makes, and sort by price, age or context length.
- **Always marked as cloud.** Models that don't run on this computer carry a badge
  with the name of who runs them.
- **Costs and budgets.** The new **Usage** page shows what requests cost and where
  each figure comes from. Set budgets in US dollars, tokens, images or requests,
  for a provider, a caller or everything. A request that doesn't fit is refused
  before anything is sent.
- **Access.** The new **Access** page makes keys for your apps and sets which models
  each one may use.
- **Sharing.** You can share a cloud model through Community Tokens, one model at a
  time and with a budget of its own. Check the provider's terms first: they may
  forbid it.

See [Cloud models](https://github.com/MrScripty/Pumas-Library/blob/main/docs/cloud-models.md).

### Library drives

- **Each drive is a complete library.** Moving a model to another drive takes its
  files, details, notes and history along.
- **Pumas finds your drives.** It looks for library drives when it starts and when
  you connect one, and offers them. It never adds one by itself.
- **0.9.x drives are completed by themselves**, without copying a weight file.
- **An unplugged drive is safe.** Its models stay in the list, but can't be edited or
  deleted until the drive is back.
- **Use a drive on another computer.** Pumas there can open the drive by itself, to
  run, edit, add and delete its models. Your library shows the changes when the
  drive is back.
- **Download straight to a drive**, and remove one from the list with **Forget this
  drive**. Forgetting deletes nothing on the drive.

### Models and images

- **Model cards are shown formatted**, with their pictures, video and audio saved
  next to the model. Nothing loads from the web when you open a card.
- **Parts.** For models made of several files, such as FLUX.3 with its text encoder
  and VAE, Pumas shows which parts are needed and which of your files fit.
- **Masks for image editing.** Paint over the part of a picture to change. The rest
  keeps its original pixels exactly. This works with stable-diffusion.cpp and Torch
  models.
- **Image editing on Torch** for Z-Image, Qwen-Image, FLUX and others.
- **More speech models.** New Torch installs bring the packages that Granite Speech
  and Voxtral need. Reinstall Torch to get them.
- **Search that works offline.** Find models shows what Pumas has already seen at
  once, and adds Hugging Face's results when they arrive.

### Community Tokens

- **No Go needed.** Pumas installs ct-agent ready-made from communitytokens.org and
  checks each download. This has not been run on a real Mac or Windows PC yet.
- **Enrolling is simpler.** Pumas asks first what to share, takes the whole command
  from the website, and says so if you paste the invite code instead. A refused
  code's message goes away once a good one works.
- **Links** to the website and the live network view are on the Community Tokens page.

### Requests

- **Network access**, so that Docker containers and other computers can use Pumas
  with a key.
- **Load models on demand.** Turn it on on the new **Requests** page, and a request
  for a model that isn't loaded waits while Pumas loads it. When memory is short,
  Pumas unloads models it loaded this way that nobody is using. Models you started
  stay, unless you allow that, and you can pin any model so that it always stays.
- **Unloading waits for the answer.** When you stop a model, it takes no new requests,
  finishes the responses it is working on and then unloads. Pumas shows how many it
  waits for. **Force stop** ends them and unloads at once. If an engine that Pumas
  runs doesn't react, Pumas ends it, and first names any other models that would
  stop with it.
- **Fair turns.** Waiting requests take turns between you, your keys and their apps.
  An app can say that somebody is waiting for the answer, or that its request can
  wait. A model that many ask for can't hold up the others forever.
- **Waiting for cloud limits.** With loading on demand turned on, a request for a
  cloud model waits when its provider asks for a pause, when as many requests run
  there as you allow, or while running requests hold a budget's money.

## Fixes

Besides those of 0.9.1:

- Quitting while a request runs works within about 20 seconds.
- When an engine crashes, the caller learns why, and the model can be loaded again
  at once.
- Torch returns large pictures, such as a detailed 2048x2048 one.
- Picture requests from apps that send only `size`, such as Open WebUI, work.
- llama.cpp refuses models that it can't run, and names the engine that can.
- Moving the pointer off a delete button cancels the delete.
- A llama.cpp model that you unload stays unloaded. A request that arrived at that
  moment could load it again.
- A model whose load failed can be started again.
- Large models on slow drives are no longer given up while llama.cpp is still
  loading them, and you can stop a load.
- If Community Tokens can't be stopped, Pumas says so and keeps trying. It used to
  show it as stopped.
- A model that 0.9.x could not move to another folder is no longer stuck. If Pumas
  can't tell that nothing was moved, it leaves the model alone and says why.
- On Linux, another program in your session could cut Pumas off from the system's
  keychain until a restart. It couldn't read your stored keys.

## Known limits

- **Only OpenRouter has been used with a real account, and only its free models.**
  For anything else, start with a key that has its own spending limit, and a
  budget of $1.
- Drives formatted with FAT or exFAT keep the layout of 0.9.x.
- Cloud models of OpenAI and Ollama Cloud can't be shared, because the providers
  don't say how long a request can be.
- A cloud model that you share takes text chats only, and refuses requests with
  settings it doesn't know, such as `top_k`. It may think even when the caller asks
  it not to.
- When OpenRouter limits one free model, all its models wait for a moment.

## Downloads

The set of files is the same as in 0.9.1, for Linux x86_64, Windows x86_64 and macOS ARM64.
"Inference" builds include the inference plugins. No build includes a runtime.
The full and no-inference installers share a product name, so install only one of
them per machine. The release also carries `PumasLibrary_0.10.0_Checksums_SHA256.txt`,
`PumasLibrary_0.10.0_ThirdPartyNotices.txt` and `LICENSE.txt`, 19 files in all.

The full list of changes is in the
[changelog](https://github.com/MrScripty/Pumas-Library/blob/main/CHANGELOG.md).
