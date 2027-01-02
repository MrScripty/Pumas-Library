# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Security

- The tools that build the installers use js-yaml 4.4.1, which fixes
  GHSA-2xrw-5p2q-h55j. The installed app does not contain js-yaml.

### Added

- The Torch server streams text answers, formats chats with the model's own chat
  template, and takes stop sequences, a seed, top-k, min-p and the repetition,
  presence and frequency penalties. What a request leaves out follows the model's
  generation config, and an answer may use the rest of the model's context instead of
  256 tokens. It refuses what it cannot do with the reason, waits for its turn on a
  busy device, and stops at the next token when the caller leaves. An FP8 model is
  refused when it loads, because Torch runs it only with code from the Hugging Face
  Hub that Pumas does not let runtimes fetch.
  ([#572](https://github.com/MrScripty/Pumas-Library/issues/572))

### Fixed

- Text answers from the Torch server report how many tokens the prompt and the
  answer have, and `finish_reason` is `length` when the token limit cut the answer
  off. Until now they always said 0 tokens and `stop`. This is for apps that ask the
  Torch server itself: Pumas's endpoint does not offer Torch text yet. Installed Torch
  runtimes get this with the Pumas update, without a reinstall.
  ([#552](https://github.com/MrScripty/Pumas-Library/issues/552))
- Torch work ends when its caller leaves. An image, a transcription, a spoken text,
  embeddings, rerank scores or a whole text answer went on to its end, because the
  Torch server never learned that the caller had gone, and the device stayed busy
  until then. A model whose load was cancelled is dropped once its files are read and
  gives its GPU memory back, instead of staying loaded. Installed Torch runtimes get
  this with the Pumas update, without a reinstall.
  ([#572](https://github.com/MrScripty/Pumas-Library/issues/572))
- Installing a version's Python packages no longer hangs when pip prints many
  errors or warnings, and a failed install says what pip said last instead of only
  its exit status.
  ([#554](https://github.com/MrScripty/Pumas-Library/issues/554))
- An older copy of a model can get its missing small files (model card, license,
  configuration, code) after the publisher replaced the weights. When the newest
  commit has other weights, Pumas goes back through the repository's history and
  takes the files from the newest commit whose weight files have the size and
  SHA-256 of every weight file the copy has. Weight files without a recorded
  SHA-256 are read from the disk first, also when the newest commit seems to match.
  The search skips commits that left the weights alone, sends at most 50 requests
  per model and stops when Hugging Face asks for a pause. When no commit matches,
  the reason says how far back Pumas looked.
  ([#531](https://github.com/MrScripty/Pumas-Library/issues/531))
- Installing Torch, vLLM or SGLang shows how far it is. The overall progress
  follows the downloaded bytes and then the steps of the install; until now it
  stayed at 25 % almost to the end. The app also shows the downloaded and total size
  and the time left, or that the total is unknown, as it is until all packages are
  chosen. Progress no longer goes back, and reaches 100 % only when the install is
  done. ([#529](https://github.com/MrScripty/Pumas-Library/issues/529))
- A new library no longer counts as the owner of the drives of a deleted one
  whose folder number the filesystem gave it. Such a drive is now looked through
  before it is added, as the drive of any other library is, and Pumas asks first
  unless the new library is at the same place as the deleted one. To tell the two
  apart, Pumas notes the ID of the library on each of its drives when it next
  sees them. Pumas 0.10.0 reads these drives as before.
  ([#532](https://github.com/MrScripty/Pumas-Library/issues/532))
- A cloud model that you share with a network such as Community Tokens stops
  thinking when the caller asks for that, if the provider's model list says that
  the model can do without (OpenRouter's does). Until now the wish was dropped, so
  callers waited longer and could run out of tokens before the answer began
  ([#548](https://github.com/MrScripty/Pumas-Library/issues/548)).
- A shared call to a cloud model is no longer refused for settings that change
  neither the cost nor which model answers: `top_k`, `min_p`, `repetition_penalty`,
  `user`, `metadata`, `store: false`, `logprobs: false` or an empty list of tools.
  They are left out, so the provider does not get `user` or `metadata`
  ([#548](https://github.com/MrScripty/Pumas-Library/issues/548)).
- When a shared call to a cloud model is refused, the Usage page says what was asked
  for: an image, more thinking, tools, another setting, or a field that Pumas does
  not know. Nothing that the caller wrote is kept. The caller is told which field it
  was, when Pumas knows it
  ([#540](https://github.com/MrScripty/Pumas-Library/issues/540)).
- When one model of OpenRouter reaches its rate limit, only that model is paused,
  and requests for the others go on. Until now one busy free model held back all of
  OpenRouter's models. When an answer says how long to wait but not whose limit it
  was, they all still pause, because the limit may be your account's
  ([#541](https://github.com/MrScripty/Pumas-Library/issues/541)).
- When Pumas was killed while it forgot a drive, a model that stays could refuse
  changes without the volumes report saying so. The report now names it, and its
  details say what to do.
  ([#510](https://github.com/MrScripty/Pumas-Library/issues/510))
- A download that you pause just when it goes on by itself, because its drive is
  back, stays paused.
  ([#510](https://github.com/MrScripty/Pumas-Library/issues/510))
- A slow drive no longer holds up the start of a download to the main drive. One to
  another drive waits at most for the short last step, not while Pumas checks the
  slow drive.
  ([#507](https://github.com/MrScripty/Pumas-Library/issues/507))
- Cancelling a download to a drive now always ends: also when one of its files
  cannot be read, when the drive goes at the last moment, or when another
  download still holds the connection that the drive had before it was pulled.
  When files stay on the drive, the volumes report says whose they are and why.
  ([#507](https://github.com/MrScripty/Pumas-Library/issues/507))

## [0.10.0] - 2027-01-02

### Added

- Models can be loaded when a request asks for them
  ([#471](https://github.com/MrScripty/Pumas-Library/issues/471)). It is off until
  you turn it on, on the new Requests page. A request for a library model that is
  not loaded then waits while Pumas loads it, with the settings it last ran with.
  All requests for a model share one load, and a load that takes longer than a
  request may wait goes on for the next one. When memory is short, or a model would
  otherwise lie partly in RAM, Pumas unloads what it loaded for a request and nobody
  uses, least recently used first. It never unloads a model you started yourself
  (unless you allow that), one that is in use, or one you keep loaded with its pin.
  A model that still does not fit, or whose drive is away, is refused with the
  reason. A failed load is not repeated by itself, and no request is moved to
  another model. You can have idle models unloaded after a time. An endpoint key may
  cause loads only when you allow it. The page shows what loads, runs and waits, why
  a model is kept, and what was unloaded for what; it can cancel a wait. Waiting
  requests take turns between you, your keys and their apps, and a model that Pumas
  may unload and others need takes at most eight more requests first, or as many as
  you set.
  An app can say that somebody is waiting for the answer, or that it can wait. A
  request for a cloud model waits when its provider asked for a pause, when as many
  requests run there as you allow, or while running requests hold the money of a
  budget.
- Community Tokens installs from the ready-made program on communitytokens.org,
  on Linux, macOS and Windows, and no longer needs git or Go. Pumas checks it
  against the SHA-256 in the site's checksum file, which guards against a broken
  download but not against a compromised site, because both come from the same
  server. The Sharing page shows the installed version and says when the site
  offers another; it changes only when you ask. The program that runs stays until
  the new one has started and answered, and **Go back** runs it again. A connector
  that Pumas 0.9 built keeps working and can switch to the ready-made program
  without enrolling again. Building from source stays possible on Linux. On macOS
  and Windows the ready-made program has not been run with Pumas yet, and the page
  says so. When the network says that an update is available or required, the page
  shows it; nothing updates by itself.
  ([#501](https://github.com/MrScripty/Pumas-Library/issues/501))
- For API clients: `install_connector` takes a `source` from the descriptor's new
  `install_options`, `restore_connector_install` goes back to the previous
  install, `list_connector_versions` answers `offered` for a download site, and
  the status names the install that stays (`installed`) and the one to go back to
  (`previous_install`). Plugin manifests can declare `direct_download` sources,
  `versionArgs` and `untested` variants.
- The Community Tokens page links to the network's website and its live view, and
  once this computer is enrolled, to its own page there. On another gateway they
  lead to that gateway's pages. The addresses come from the plugin's manifest and
  open in your browser.
  ([#506](https://github.com/MrScripty/Pumas-Library/issues/506))
- Cloud models can be shared through a connector such as Community Tokens. It is
  off until you choose a model, one at a time, and each provider asks first: the
  prompts of strangers go to it under your account, you pay and answer for them,
  and its terms may forbid sharing. A model needs a budget in US dollars for the
  connector itself and a known price for the longest request. It leaves the
  network when the budget has no room for one more such request, and returns
  when it resets. Callers can send text chats only. They see neither the
  provider nor the cost, and calls that run end when you take back the model, the
  provider, the budget or sharing. A model that comes from the network itself is
  never shared again. Models whose longest request has no known cost cannot be
  shared: those of OpenAI and Ollama's cloud, whose lists do not say how long a
  request can be, and those of OpenRouter with a price for web searches.
- Budgets and the cost of cloud models in the app. The Usage page shows what
  requests cost and where each figure comes from, and says which requests have an
  unknown or unsettled cost. Budgets are set there, on the Cloud models page for
  a provider and on the Access page for a caller. A switch on the Cloud models
  page lets the app and local apps without a key use a provider's models, and the
  Access page grants a caller one of them, all of a provider or all there are,
  with its budgets beside the form.
- Requests to cloud models, through `/v1/chat/completions`, `/v1/completions`,
  `/v1/embeddings`, `/v1/images/generations` and `/v1/model-operations`, whole
  and streamed, for each provider as far as its API goes. A caller needs a grant
  and, unless it is the owner, a budget. Pumas sends a request once and never
  moves it to another model. It records the provider's id of the request, the
  usage it reported, and the cost with its source. A request that does not fit a
  budget is refused with `budget_exceeded` before anything is sent, and the
  headers `X-Pumas-Max-Cost`, `X-Pumas-Group-Max-Cost` and
  `X-Pumas-App-Max-Cost` let a caller limit its own spending.
  **Only OpenRouter has been used with a real account, and only its free
  models.** The rest was tested against servers that answer as the providers
  document. Before you rely on it, use a key with a spending limit of its own
  and a budget of $1, compare the price of a model, the cost of one short answer
  and that of a stopped one with the provider's page, and see a budget refuse.
  [Cloud models](docs/cloud-models.md) lists the checks. A request that a
  provider refuses with 503 is not charged here but may still be on its bill, so
  the record of a refusal that is not charged keeps the HTTP status.
- A web search that a provider makes by itself cannot pass a budget unseen. A
  budget in dollars or tokens refuses the models that search whatever they are
  asked, such as OpenAI's search models and Perplexity's on OpenRouter, and
  OpenRouter's routers, such as Auto and Fusion, with the reason; a price you
  enter yourself does not change that. The web search that an
  OpenRouter account can add to every request is turned off for your own requests
  too, unless they send `plugins`. A search that took place is in the recorded
  cost where the provider reports it, and otherwise the cost is shown as unknown
  or unsettled. The same goes for a request with a field Pumas does not know.
  See [Web searches](docs/cloud-models.md#web-searches).
- Budgets for cloud models, in US dollars, tokens, images or requests, for a
  day, a week, a month, a number of days or in total. A budget covers a
  provider, a caller, a user label or everything. What a request can cost at
  most is reserved on the disk before it is sent and settled after it, so
  concurrent requests cannot pass a limit together, nor can a crash lose what
  was spent. `get_budgets`, `set_budget` and `remove_budget` over JSON-RPC. Usage
  reports now hold the cost of cloud requests with its source; a cost that is
  not known is counted, and never shown as zero.
- The usage ledger no longer grows with every request. Records of days more than
  35 days ago become daily totals, with which every report, connector total and
  budget stays the same, and the freed space goes back to the disk. After 400
  days the totals no longer name the app and group a caller gave.
- Cloud providers as a new kind of plugin, `remote_provider`, with manifests
  for OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama Cloud and Community
  Tokens' gateway. A manifest says where a provider's model list and prices
  are, and never holds a model name or a price. API keys get their own secret
  kind, `pumas-library.provider-credential`.
- **Parts**: connect the files of a model that is loaded from several, such as
  FLUX.3 with its text encoder and VAE. A model's details, and the panel that
  runs it, show the parts its engine needs, what is connected, and which
  library files fit each part, with the reason. When exactly one file is
  confirmed to fit a part, it is suggested; you still save the choice. A part
  the library does not have is named by the kind of file that is missing. It
  works for stable-diffusion.cpp and Strata. `get_model_parts` returns the
  same answer.
- Pumas can read the model lists and prices of cloud providers. Nothing is
  contacted until the owner accepts a provider's notice and turns it on. Each
  model keeps the facts the provider states, the time and place they were read,
  and its price with its age, or why there is none. When a read fails, the last
  list and prices stay, marked as old. The owner can enter a price of their
  own. The API key goes only to the origin it was entered for.
- A **Cloud models** page in the desktop app: turn a provider on after its
  notice, enter its API key, see its state, and browse its models with their
  prices and how old those are. Show only free models, or those that take or make
  text, images, audio, video or embeddings, and sort them by input or output
  price, age or context length. A model counts as free only when its provider
  charges nothing for input and output and states no other charge;
  `get_remote_catalog` says so in `free`. What a provider's
  list does not say cannot be filtered: OpenAI and Gemini do not state what their
  models take or make. Models that do not run on this machine carry a badge with
  the name of who runs them.
- Models of cloud providers in `/v1/models`, `/v1/served-models` and
  `/v1/capabilities`, for callers the owner granted them, with the provider's
  state, the price with its source and age, and when the facts were read. Every
  entry now says where the work runs in `execution_location` (`local` or
  `remote`); a model on an external server on another machine is `remote` too.
  A served alias
  that begins with a cloud provider's id and `:` is refused.
- The desktop app can set up cloud providers: `get_remote_providers`,
  `set_remote_provider`, `get_remote_catalog` and `refresh_remote_catalog` over
  JSON-RPC, with state changes on `/events/remote-provider-updates`. No answer
  or event holds an API key.
- Masks for image editing with stable-diffusion.cpp models. An image part of
  a `/v1/model-operations` prompt can have `"role": "mask"`: white changes,
  black is kept. Models list the roles they take in `image_roles`, and a mask
  that a model, a capability or the source image cannot use is refused with
  the reason. The **Try it** panel lets you paint the mask over the image or
  load one from a file.
- A masked image edit keeps the original pixels outside the mask, exactly, with
  stable-diffusion.cpp and Torch models. Before, the whole picture came back
  slightly changed. The edit starts inside the marked area over three pixels, so
  its edge shows no line. Transparency, 16 bits per channel and the colour
  profile of the source are kept. The answer's new `kept_area` says `exact`, or
  `scaled` or `not_kept` with the reason, for example when the output's size is
  not the source's.
- Image editing with Torch models, with or without a mask. Z-Image,
  Qwen-Image, FLUX and other Diffusers packages that only made images from text
  now also take a source image, and a mask where Diffusers has an inpainting
  pipeline for them. Pumas finds this out from the loaded package. Edit-only
  packages (such as Qwen-Image-Edit) can be used too; a request a model cannot
  serve is refused with the reason.
- `image_generation` takes `strength` (0 to 1), how far the source image may
  change, on models that start from one.
- Image-to-image models without reference images, such as FLUX.1 Fill and
  SDXL inpainting, now accept an image to edit.
- Model cards are shown formatted, with headings, lists, wide tables, code and
  the images stored with the model. The facts at the top of a card (license,
  base model, languages and so on) are listed by name. Markdown licenses and
  your own notes use the same display. Nothing loads from the web when you
  open a card; a file that is not stored shows a placeholder with the reason.
- The images, video and audio a model card shows are saved with the model when
  it is downloaded or imported. For models you already have, **Library
  maintenance** and the card's own tab show how many files and bytes are
  missing and fetch them when you ask. A setting limits the size (200 MB) and
  number (200) of files per model. Files on private or local addresses are
  never fetched, and each file that is not saved says why.
- `get_card_media_settings` and `set_card_media_settings`; the companion
  backfill reports `card_media` per model and in total.
- `get_model_documents` also returns each document's `format`, `body`,
  `front_matter` and `assets`. `content` is unchanged.
- The library crate has one access policy (`pumas_library::access`): grants
  say which models the owner, a plugin or an endpoint key may use, for local
  models and for models of remote providers. Endpoint keys are kept in the OS
  keychain.
- `/v1` and model operations accept endpoint keys. A key sees and uses only
  the models and operations it is granted; anything else is refused with
  `access_denied` and the reason. A revoked key gets 401. Requests without a
  key work as before, unless you turn on `require_endpoint_key`.
- JSON-RPC methods to manage access: `get_access_policy`, `set_access_grant`,
  `remove_access_grant`, `check_access`, `set_access_settings`,
  `create_endpoint_key`, `rotate_endpoint_key` and `revoke_endpoint_key`.
- **Download to** another library drive (Find models). The files go straight to
  that drive, with nothing on the main drive first. Pumas checks the space, the
  drive and whether the library already has the model before it downloads. When
  the drive is pulled out, the download waits, and goes on by itself when the
  drive is back, also at another place. It also waits while another Pumas has the
  drive open by itself, and that is not possible while the download runs.
  `download_model_from_hf` and
  `start_model_download_from_hf` take an optional `volume_id`. The progress of a
  download has `volumeId`, and `waitingForVolume` with the reason. A start that a
  volume refuses has the code in `volume_refusal`, as in the volume methods.
- **Forget this drive** (Library maintenance → Library volumes) for a library
  drive that is not coming back. It says first which models leave the library
  and which stay with files they have elsewhere. It also settles moves that
  waited for the drive and held their model, and keeps files that a move back had
  already copied. The details of the models that go are saved in the library's
  folder, and the app says where. Nothing on the drive is changed, and a
  connected drive is refused. The new RPC method is `forget_library_volume`.
- Pumas looks for library drives it does not use yet: at startup, on request and
  when a drive is connected. It offers them and never adds one by itself; a
  dismissed offer stays dismissed. A found library or v0.9.0 volume can be
  opened to see its models, their files and sizes and which library owns it,
  without changing anything on the drive. A drive that cannot be opened says
  why. Network drives are not touched. The new RPC methods are
  `find_library_volumes`, `open_found_library_volume` and
  `dismiss_found_library_volume`; `list_library_volumes` also returns `found`,
  `found_search` and `main_drive_marker`.
- **Library volumes** (Library maintenance) lists found library drives, says
  what each one is or why it cannot be opened, shows what is inside, and can
  dismiss an offer or look again.
- Pumas puts a small `.pumas-volume` marker at the top of the drive the library
  is on, if it may write there, so another computer finds the library.
- Find models shows matching models Pumas has already seen at once, and adds
  Hugging Face's own results when they arrive. Saved results say when they were
  last seen, and no model is listed twice.
- `search_hf_models` takes `local` (`only` for the models Pumas has seen,
  without a request; `include` to add them after the search's own results) and
  `session` (one search box, whose typing sends only the last search). Its
  answer says where it comes from (`answered_from`, `observed_at`) and why
  Hugging Face did not answer (`notice`).
- A usage ledger: Pumas records each request that runs a model, with who asked,
  the model, how it ended and the tokens, images or audio seconds the answer
  reported. It keeps no prompt or answer text. `get_usage_report` gives totals
  by principal, user, app, group, provider, model, operation or day. Records
  are kept until you set a retention (`set_usage_settings`) or clear them
  (`clear_usage_records`). Requests may name their app and group in the
  `X-Pumas-App` and `X-Pumas-Group` headers.
- **Access** page: shows who may use the models Pumas serves, and lets you make,
  replace and revoke endpoint keys, choose what each key may use, and refuse
  apps that send no key.
- **Network access** to the models, off by default: on the **Access** page, or
  with `pumas-rpc --network-address`, choose one address and a port where
  containers and other computers can use the models. Every app needs an endpoint
  key and gets only what that key is granted; nothing else of Pumas can be
  reached there. Pictures and recordings must be inside the request, and a
  runtime gets only copies that Pumas wrote. Traffic is encrypted with a
  certificate Pumas makes, whose fingerprint is shown, or with your own; plain
  HTTP is only for a virtual network on the same computer, such as Docker's.
  Pumas shows the base URL, examples and who can connect, and never changes your
  firewall. JSON-RPC: `get_network_endpoint`, `set_network_endpoint`,
  `create_network_certificate` and `use_network_certificate`.
- **Usage** page: requests, tokens, images and audio by model, caller, user,
  app, group, use, engine or day. It also sets how long records are kept and
  clears them.
- Each library volume holds everything about its models. Moving a model to
  another drive moves its files, details, notes and history there, into a folder
  with a database of its own, so the drive has all of it when it is connected to
  another computer. The main volume keeps a copy to list and search. A
  model's details are stored on its drive first.
- `choose_library_volume_records` for a drive that comes back with other records
  than this library knows, for example after an older copy of it was restored:
  nothing on it changes until you choose which to keep. `list_library_volumes`
  says in `changes_refused` why the models of a drive cannot be changed now.
- Models that Pumas 0.9.0 moved to another drive are completed by themselves
  the first time the drive is connected: in the background, one at a time,
  without copying or changing a weight file. It continues after a stop, and
  says why a model has to wait. Drives formatted with FAT or exFAT are left as
  they are. See [Library drives of 0.9.0](docs/library-upgrade.md#library-drives-of-090).
- **Library volumes** shows how far the models of a drive are completed, why
  some wait, why a drive's models cannot be changed, and lets you choose
  between two sets of records of a returned drive.
- A library volume can be used without the library it belongs to:
  `pumas-rpc --library-volume <folder>`, or
  `PumasApi::builder(root).with_library_volume(folder)`. Its models can be run,
  edited, added and deleted, and its own library shows that when the drive is
  back. The drive is looked through first and refused with a reason when
  something in it leads elsewhere or is no file; `check_library_volume` does only that. While
  it is open, no other Pumas on the computer writes to it. Settings, runtimes,
  secrets and downloads stay with this computer.
- `register_library_volume` adds a volume of another library with the details of
  its models, once a person confirms it when that library cannot be checked
  (`take_over`). `is_volume` says which found drives can be added or opened by
  themselves.
- **Found drives** has **Add to this library** and **Open by itself** for a drive
  of another library. The second restarts Pumas with only that drive; a line at
  the top says so and has **Open my library**. When the drive cannot be opened,
  your own library opens and the line says why.

### Changed

- Stopping a model waits for the responses that run on it. From that moment the
  model takes no new requests, and once the last response is complete it is
  unloaded, for every engine and also for shared calls. The model's row, its run
  panel and the Requests page show how many responses it waits for, with **Force
  stop** to end them and unload at once. If an engine that Pumas runs does not let
  go of a model, Pumas ends the engine; when other models run in it, you are told
  which and asked first. A server that Pumas does not run is never ended, and you
  are told why the model stayed. Before, an unload could cut off a response, or be
  refused because the model was busy.
- A cloud model shared through Community Tokens also accepts a request that turns
  thinking off through the chat template or the `reasoning` field, and the
  `reasoning_effort` values `minimal` and `low`. Such requests used to be refused.
  The model may still think when it was asked not to.
- For API clients: `unserve_model` takes `force` and can answer `force_also_stops`,
  the models that a forced unload ends too. It can now take as long as the running
  responses do. The serving status lists the unloads in progress as `unloads`, each
  with `waits_for`, `also_stops` and `forced`, and under `failed_unloads` why a
  model stayed.
- The details of a model cannot be changed while its drive is not connected or
  is write-protected, and the model cannot be deleted. The refusal says why, in
  the app and over the API. Such a model is still listed, and one on a
  write-protected drive still runs.
- Pumas 0.9.0 and older versions down to 0.8.0 refuse a library after a model
  was moved with this version, without changing it. The database is saved before
  as `shared-resources/models/.pumas-volumes/models-before-0.10.0.db`.
- The usage totals of a connector are now read from the usage ledger. Counts
  from earlier versions are taken over at the first start.
- The models you share through a connector are now grants of the access policy,
  so a model can be shared for some endpoints only. Your picked models, their
  names and the allowed endpoints are taken over at the first start.
- Everything Pumas keeps from Hugging Face (searches, models, file lists and
  details) is now in one searchable database, under the one size limit. What
  earlier versions saved is moved into it at the first start.
- A search that cannot reach Hugging Face, or that Hugging Face refuses because
  of too many requests, now answers with the matching models Pumas has seen and
  says so. Before, it was an error.
- Fewer Hugging Face requests: details of a model that any earlier search
  listed need none, signed in or not; a search for fewer results than an
  earlier one is answered by it; identical searches at the same time share one
  request; and while Hugging Face asks for a pause, only **Refresh** still
  sends a search, and no file sizes are requested for results.
- The interface no longer includes React Aria and `loglevel`; small hooks and
  a logger of its own replace them. Tooltips behave as before.
- Pumas builds with Rust 1.99.1 (was 1.92.0). The code changes are lint fixes
  only; behaviour is unchanged. No minimum Rust version is declared.
- Pumas builds with TypeScript 6.0 (was 5.8). The desktop app's compiled code
  is identical.
- Pumas builds from fewer Rust packages. Unused ones are gone, a small cache
  of our own replaces `mini-moka`, and a headless build no longer compiles the
  image and audio packages that only the inference plugins use.

### Fixed

- A model that was unloaded from a llama.cpp router no longer comes back by itself.
  The router says that it unloads a model before the model's process has ended.
  Pumas took it off the list at once, read there that it was still loaded, and put
  it back. The next request then had the router load it again, next to whatever was
  loaded in its place. An unload now ends when the router says that the model is
  gone, and until then no request goes to it. If the router keeps the model for
  more than 15 seconds, or does not answer, the model stays on the list and you are
  told which of the two it was. That also holds when the program that asked for the
  unload hangs up.
- A model whose load failed in a llama.cpp router that Pumas runs, such as for lack
  of memory, can be started again. It was refused with "model already has a loaded
  or unresolved serving operation on this profile" until the profile was restarted.
- A large model on llama.cpp may take as long to load as it needs. Pumas gave up
  after 60 or 180 seconds although the server was still loading it, and left a
  router's model with an unknown outcome until its profile was stopped. Now the
  load is followed while the server says that it goes on, and given up after
  60 seconds without a sign. You see how long a model has been loading, and can
  stop the load. Unloading another model from the same router while it loads one
  is refused with that reason instead of waiting. When a router that fell silent answers again, Pumas sees by
  itself whether the model is loaded.
- A registered drive that hangs no longer keeps models on other drives from being
  loaded when a request asks for them. Pumas asks only the drives a model uses.
- In a narrow window the page no longer gets wider than the window, which hid the
  close button and the ends of lines.
- Cancelling many downloads at the same time no longer fails when Pumas is busy.
  Such a failure kept the library from changing anything else. The cancels wait
  for their turn now, and one whose drive is pulled out meanwhile ends without
  the drive.
- The Sharing page asks for the models and request types to share before the
  enrolment form, and says there what is still missing before a code is sent.
  Enrolling with no request type allowed used to fail with "enrolment needs at
  least one allowed endpoint (set_connector_policy)", which named no switch on
  the page. Every request type still starts off.
  Text that is the network's invite code, which belongs on the network's page, is
  recognised before anything is sent. The whole command from that page can be
  pasted: Pumas takes the code out of it, shows the server if it names another
  one, and never runs it. An error on that page goes away when what it was about
  succeeds: a refused code with the next attempt, a failed connection once the
  connector is online. A code the network does not know says that it may belong
  to another gateway. The steps match the page as it is now. API clients can
  ask first with `read_connector_enrollment_code`.
  ([#502](https://github.com/MrScripty/Pumas-Library/issues/502))
- When a connector such as Community Tokens could not be ended, the page said that
  it had stopped, and nothing tried again. It now stays at stopping, shows the
  reason and tries again until the connector has ended. Quitting Pumas tries only
  once. An enrolment keeps its token even if the program that made it has not
  ended.
  ([#504](https://github.com/MrScripty/Pumas-Library/issues/504))
- On Windows, a Pumas that ended at the moment it started a runtime or connector
  could leave that program behind, suspended before it ever ran. Windows now ends
  it with Pumas.
  ([#504](https://github.com/MrScripty/Pumas-Library/issues/504))
- Building Community Tokens from source without Go, or with one that is too old,
  now names the Go version the source needs and points to go.dev. It used to
  suggest the system's package manager, whose Go can be too old.
  ([#501](https://github.com/MrScripty/Pumas-Library/issues/501))
- Several copies of Pumas that mark one drive at the same moment no longer
  replace each other's marker: one at a time reads and writes it.
- When moving a model back to the main drive stopped half way, background work
  could write the library's older details over ones that another computer had
  changed on the drive. Nothing changes them now until the move is finished.
- **Library volumes** and `list_library_volumes` say in advance when a model
  that is on the main drive again takes no changes, because its former copy is
  not removed yet. Removing its volume no longer says to move that model to the
  main drive, where it already is.
- An additional library drive on Windows or macOS that comes back at another
  drive letter or mount point is online without registering it again, and the
  links to its models follow it. Before, only Linux knew a drive by itself. A
  drive that 0.9.0 registered is known the first time Pumas sees it at its old
  place, or when its folder is added again at the new one.
- When two library drives changed places (mount points or drive letters), the
  links to their models were mixed up. Each model now follows its own drive.
- On Windows, a link that Pumas made for an app could be shown as a conflict,
  because Windows can read the link's target back in another form.
- After a model was moved back to the main drive, its copy on the volume is only
  removed when it is still the file that was copied. A copy of that drive with
  another version of the file keeps it.
- New Torch installs bring torchaudio and mistral-common, which speech models
  such as Granite Speech and Voxtral need. An install downloads about 18 MB
  more. A Torch version you already have gets them only when you remove it and
  install it again. Where a package does not exist for your Torch build or
  Python, the rest is installed, and a model that needs it says so instead of
  advising a reinstall. An install also no longer fails when the official index
  has no torchvision for it; image support is left out with the reason.
- A Torch speech model that fails while speaking a text is answered with a reason
  written by Pumas. The answer could contain the library's own error text, which
  is now only in the runtime log.
- A Torch speech recognition model whose folder lacks the settings for preparing a
  recording is refused with the names of the missing files. Before, the reason only
  gave one as an example and pointed to the runtime log.
- `/v1/images/generations` takes OpenAI's `size`, such as `512x512`, for local
  models, also from a connector's callers. Apps that send only `size`, such as
  Open WebUI, were refused. A `size` that contradicts `width` or `height` is
  refused with the reason.
- A connector's caller whose image request cannot work, for example without a
  width and height, is told why. When a model cannot take a request, the answer
  no longer advises to retry it.
- An image request with a value of the wrong type is refused with the field's name
  and what it must hold, such as "width must be a whole number from 1 to
  4294967295".
- A llama.cpp router you run yourself, used as an external preset, no longer
  needs a llama.cpp version installed by Pumas.
- llama.cpp and other language model engines refuse a GGUF whose header shows
  another kind of model, such as a FLUX diffusion model, before anything
  starts. The reason names the engine that can run it. Before, llama.cpp took
  the file and failed to load it.
- A model llama.cpp fails to load no longer leaves its router needing a
  restart when the router confirms that the model is not loaded. The error now
  includes the router's reason.
- Text-to-image requests to stable-diffusion.cpp models accept `steps`,
  `guidance`, `sampling_method` and `scheduler`, as their capabilities say.
  Before, only requests with an image did.
- The **Try it** panel no longer shows Width and Height twice for models that
  take an image. `/v1/model-operations` now lists each option once.
- Quitting while a request is running stops the request and exits normally
  within about 20 seconds. Before, Pumas could wait without end, or exit with
  an error and keep its claim on the library, which blocked the next start.
- Cleaning up broken links says which ones could not be removed, and why. One
  that cannot be read no longer stops the others.
- When Torch takes too long to start on a busy computer, Pumas says so and asks
  you to try again. It used to advise removing and reinstalling the runtime.
  The check now follows the import and gives up only when it stops moving.
- Typed Torch image requests accept `steps` and `guidance`; they win over the
  model's saved values.
- Moving the pointer off a hold-to-delete button now cancels the delete. It
  used to carry on, and deleted the model or cancelled the download even
  though the pointer had left the button.
- `scripts/system-check.sh` reads the Rust version from `rust-toolchain.toml`
  again. It reported every `rustc` version as correct.
- Repairing a llama.cpp CUDA install stops with the reason when the system
  cannot supply random numbers. Before, it carried on with a predictable
  directory name.
- Torch returns large finished pictures. A picture over 8 MiB, such as a detailed
  2048x2048 one, was made and then refused. The limit now follows from the size
  asked for, and a refusal says what is wrong with the picture.
- When an engine stops by itself during a request, the caller is told so, and
  that it ran out of GPU memory if the engine's output says it. Before, the
  caller only learned that the connection was lost.
- A model whose engine crashed can be loaded again without first stopping its
  profile.
- Closing Pumas after an engine crashed or could not start works again. It ended
  with "instance shutdown incomplete" and left an instance entry that blocked
  the next start. While an older engine process may still run, its profile
  cannot be edited or deleted; the refusal says why.
- When a scan could not move a model to another folder, for example because the
  folder above it is read-only, Pumas could not close, and no later scan moved
  the model. If nothing was moved, Pumas closes now, and the next full scan
  tries again.
- A model that v0.9.0 or v0.9.1 could not move to another folder is no longer
  stuck. The next full scan moves it if the disk shows that nothing was moved.
  Otherwise the model stays as it is, and the log and a refused change say why.
  Such a model no longer stops the scan when the library has another copy of it.

### Documentation

- The designs of this release are recorded in ADR 0018 (cloud models, access and
  budgets), ADR 0019 (library drives that each open as a complete library), ADR
  0020 (network access) and ADR 0021 (loading on demand and the order of requests).

### Removed

- **Local Ollama.** Pumas no longer installs, starts, stops, imports into or
  serves through a local Ollama. llama.cpp runs the GGUF models in your
  library, and Ollama's own models are available through Ollama Cloud under
  cloud models. An install that used Ollama is told once, and keeps
  everything:
  - each model with a saved Ollama route gets a llama.cpp preset proposed with
    the same device, settings and name for clients. Nothing changes until you
    accept it, and a model llama.cpp cannot run says why. Run any other model
    you used on Ollama from the library, on an engine that can run it;
  - old Ollama presets stay until you delete them, and refuse to start with
    the reason;
  - the Ollama versions Pumas installed are shown with their size and removed
    only when you ask. Ollama's own models are never touched;
  - an Ollama that Pumas itself had started is stopped at the first start. One
    you started is left alone, and you can keep using it directly.
- The methods for local Ollama (`launch_ollama`, `stop_ollama`,
  `is_ollama_running` and `ollama_*`) answer with the reason, and
  `ollama_running` is always `false`. New methods show and settle what is
  left: `get_local_ollama_removal`, `accept_local_ollama_proposal`,
  `acknowledge_local_ollama_removal` and `remove_local_ollama_versions`.
- For Rust callers, `RuntimeProfileConfig::default_ollama`,
  `ProviderBehavior::ollama`, `AppId::Ollama`, `OllamaClient` and
  `VersionManager::launch_version` are gone. `RuntimeProfileConfig::managed`
  makes a preset for any engine.

### Security

- The desktop packaging and lint tools no longer use `tar`, `minimatch` and
  `semver` versions with known advisories. None of the three was part of an
  installed Pumas.
- On Linux, `zbus` and `zvariant`, through which Pumas reaches the system
  keychain, are updated. They fix RUSTSEC-2026-0724, RUSTSEC-2026-0740 and
  RUSTSEC-2026-0741. Another program in your session could cut that connection,
  and Pumas could then not read saved keys until it restarts. An oversized
  answer from the keychain service could use up memory. None of them gives
  access to stored keys.
  The update also has the fix for RUSTSEC-2026-0752, which affects only programs
  that offer a D-Bus service. Pumas offers none.
- The AWS SDK is updated, which brings in the `lru` release that fixes
  RUSTSEC-2026-0253. The advisory check has no exceptions left. The other Rust
  packages take their current compatible versions.
- The Python lock that continuous integration tests with moves to FastAPI
  0.168.4, Uvicorn 0.58.0 and Starlette 1.11.2, close to what a new Torch
  install gets. It had stayed on Starlette 0.50.0, which has five known
  advisories. What Pumas installs is unchanged.

## [0.9.1] - 2026-12-26

### Removed

- The two verified combinations of Torch 2.9.1 in the install dialog. Their
  recorded packages are outdated. Torch 2.9.1 is still offered, also with
  Nunchaku, and installs current packages. Nunchaku has not been tried with
  those.
- SPDX SBOM files (`*.spdx.json`) from the release downloads.

### Fixed

- New Torch installs on Linux and macOS work again. Since 2026-12-26 they failed
  at the end with "Staged wheel RECORD names a missing or linked file", in every
  version that checks installed packages: `regex` 2026.12.26, which Transformers
  needs, brings compiled Python files that pip records twice.
- Rescanning or rebuilding the library no longer loses your review edits, their
  history, dependency choices or link exclusions. Before, a deep scan removed
  them for every model, and a normal start or rescan removed them for any model
  whose folder was away for a moment, for example with its drive unplugged.
- A model whose files are missing stays in the list, marked **Files missing**
  with the reason, and returns to normal when its files do. It can be deleted,
  and a new download or import may take its place. Before, it disappeared with
  everything you had recorded about it.
- A model folder you move by hand keeps its review edits, dependency choices and
  link exclusions at the new place. A folder renamed onto a missing model is not
  joined with it when you have recorded something about both; the log says how to
  settle it.
- Downloading or importing a missing model again keeps your review edits and
  their history. The list shows the details of the new files until you review
  the model again.
- An interrupted download no longer leaves its temporary details behind as the
  model's original ones.
- The library consistency report no longer lists a model that is marked as
  missing under `stale_index_rows`.
- Automatic duplicate cleanup leaves a copy in place, and reports it, when you
  have recorded something about that copy.
- The library database (`models.db`) no longer grows while nothing changes.
  Starting, scanning and rebuilding an unchanged library add no rows. Older
  versions could add one row per scan for some models; one library reached
  3.35 GB with 14 MB of contents.
- A library database that is much larger than its contents shrinks by itself
  right after the first start of this version. The start does not wait for it.
  The library may answer late for about a second, longer on a slow disk. The
  log names the table that grew. If there is not enough room for it, the
  database stays as it is, the log says why, and Pumas tries again at the next
  start or full reconciliation.
- The library update feed keeps only the latest event of each kind for each
  model. Programs that follow it still receive every change they have not seen,
  and are still told to read the library again when their cursor cannot be
  answered.
- Closing Pumas while a library scan runs, or after one has failed, works. It
  could end with "instance shutdown incomplete" and leave an instance entry that
  blocked the next start.
- Speech recognition on Torch works with models that take a recording inside a
  prompt, such as Qwen3-ASR. Pumas now reads from the model's own processor how
  it takes a recording. Every transcription with these models used to fail with
  a 502 that gave no reason. English-only Whisper models work too; they refused
  every recording because Pumas named a language, and now refuse only languages
  other than English. A model that needs something Pumas does not have is refused
  when it loads, and a recording a model cannot process is answered with the
  reason.
- Downloading a quant such as `Q6_K` no longer also fetches a longer-named one
  (`Q6_K_L`) from the same repository, and its size counts only its own files.
- An S3 import whose main GGUF file is empty or shorter than a GGUF header is
  refused with that reason. It used to be added to the library.
- Package facts list a package's named chat templates. They looked in
  `chat_templates/`, but Transformers keeps them in
  `additional_chat_templates/`. Downloads of one quant or of chosen files now
  bring that folder too.
- Served models tagged with tasks such as `visual-question-answering`,
  `summarization` or `image-to-image` now offer the operations their engine
  runs. Serving accepted them, but typed operations refused them.
- A shared answer that is or holds an error is counted as failed, not as
  completed, also when the runtime sent it with a status of success.

### Security

- zstd, which unpacks downloaded runtime archives, is updated to 1.6.0. It fixes
  CVE-2026-124851, where damaged data could expose uninitialized memory, and
  other memory errors. The JPEG decoder for image input gets two memory safety
  fixes.
- The desktop app moves from Electron 45.7.0 to 45.8.2, with Chromium
  156.0.8078.159, Node 24.24.0 and Electron's backported fixes for Chromium, V8,
  Skia, PDFium and ANGLE.
- The Torch server checks its access token on every route except `/health`, also
  with the older packages of a Torch runtime installed earlier. No reinstall is
  needed.
- Calls that a connector such as Community Tokens brings can no longer make a
  runtime open a file or an address. Media must be inside the request, as strict
  base64, and the runtime never gets it as it was sent: Pumas reads each PNG,
  JPEG, WebP, GIF or BMP picture and each recording, and passes on a PNG or a WAV
  of its own. It scales a picture down to 4096 pixels on a side and 4,194,304 in
  all, and further when the request would get too large. Video, files that cannot
  be read, and files that take more than 60 seconds to read are refused with the
  reason. A request that waits as long for the files of others is told to retry
  (503). Your own apps on this computer can still send addresses.
- A connector's callers can use only the fields Pumas knows for a route, and no
  other reaches the runtime. A request is refused, with the field's name, when
  leaving it out would change the answer in a way Pumas knows of: media in a field
  where the route takes none, `n` above 1, `negative_prompt`, `steps`, `guidance`,
  `size` and the like for an image, `instructions` and `language` for speech, and
  `json_schema`, `format` and the `guided_…` fields for a chat, which has
  `response_format` and `grammar` for that. Every other field is left out, and the
  caller is not told. That includes other names for a limit, such as `n_predict`
  for `max_tokens` or `n_cmpl` for `n`, and the settings with which Ollama loads a
  model, such as `num_ctx`.
- Numbers of a connector's callers by which a runtime makes room are held to what
  the model can use: `repeat_last_n` and `dry_penalty_last_n` to its context,
  `top_logprobs` to 20, and `samplers` and `dry_sequence_breakers` to 32 names.
- When a shared answer is an error or breaks off, a connector's caller no longer
  gets the runtime's own words, which can hold a local path.
- An audio file is decoded only when it is one of the known containers and the
  model takes it, and FFmpeg is told which container it reads. The known ones are
  WAV, MP3, AAC, AC-3, FLAC, WavPack, Ogg, M4A or MP4, WebM or Matroska, AIFF, AU,
  CAF, W64, AMR and WMA. A conversion that takes more than 60 seconds is ended.
  This applies to your own apps too.

## [0.9.0] - 2026-12-23

### Deprecated

- **Local inference through Ollama will be removed in v0.10.0.** From then
  on, Pumas supports Ollama for cloud models only (Ollama Cloud). llama.cpp
  serves the same GGUF models locally, and the models in your library are
  kept.

### Added

- vLLM and SGLang plugins: managed Tier 1 OpenAI-compatible servers, one per
  served model, installed from their official releases into managed Python
  environments that resolve each release's own Torch with no pins. vLLM runs
  on Linux and WSL2 on the GPU (`cuda` build) or the CPU (`cpu` build).
  SGLang runs on Linux with an NVIDIA GPU. Both use one shared install,
  launch, readiness and serving mechanism, with usage statistics off.
  SGLang needs the host's CUDA compiler (`nvcc`): without it, its install and
  launch are refused with a reason naming it; Pumas never installs the
  toolkit. `/v1/models` reports their engine, version and device. Both
  serve OpenAI tool calls and separate the model's thinking: each launch
  passes the tool-call and reasoning parsers that the model's own
  `config.json` and chat template call for, chosen by rules in the plugin
  manifests. A model that matches no rule is served without a parser, with
  the reason. `/v1/models`, `/v1/served-models` and `/v1/capabilities`
  report each serving's `tool_calls` and `reasoning`. A preset can choose a
  parser or turn one off. See
  [docs/runtimes/vllm-sglang.md](docs/runtimes/vllm-sglang.md).
- vLLM and SGLang apply a model's saved settings, including its Thinking
  Level. Transformers text models have a settings surface: the Thinking
  Level is offered when the model's own chat template has thinking controls
  and reaches the template through `chat_template_kwargs` on chat requests,
  and the sampling settings are sent as each server's own fields. The
  editor shows them as applied for both servers.
- Community Tokens can install ct-agent from upstream's published GitHub
  releases on Linux, Windows and macOS (Apple Silicon), on x86_64 and arm64,
  through a new `release_binary` installer. It lists every release,
  prereleases included, with the shared GitHub client and its cache
  (`list_connector_versions`). It installs any release (`install_connector`
  takes an optional `version`; without one it takes the newest full
  release, else the newest prerelease). It picks upstream's asset for the
  host (`ct-agent-linux-amd64`, `ct-agent-windows-arm64.exe` and so on) and
  installs it only when its SHA-256 matches both the digest GitHub
  publishes for it and the release's `SHA256SUMS`. Upstream has published
  no release yet, so every release variant is `planned` with the reason
  "Waiting for upstream's first published ct-agent release". Once a release
  is published, the platforms Pumas ships (Linux x86_64, Windows x86_64 and
  macOS on Apple Silicon) need only its evidence; Linux and Windows arm64
  also wait for a Pumas build.
- A Build job, "Community Tokens connector E2E (windows-2025)", checks
  Pumas's side of the connector on Windows on every backend change: secrets
  on inherited pipe handles, the `CTRL_BREAK_EVENT` drain, the
  kill-on-close Job and the process group. As a test fixture, the job adds a
  CI-only variant that builds `ct-agent.exe` from upstream `main`. A local
  `ct-gateway` from the same commit runs in WSL 1, and a stub engine stands
  behind Pumas's gateway, so no model is downloaded. The connector enrols
  with a confirmation code, shares, serves a chat call and a streamed call,
  drains during a stream, comes back after a restart with its box token from
  Credential Manager, and ends its process tree on an abort. Its secrets
  never appear in its argv or environment. The record is
  [`evidence/community-tokens-windows-x86_64-connector.json`](launcher-data/plugins/evidence/community-tokens-windows-x86_64-connector.json);
  it is evidence for Pumas's Windows support, not for a release variant.

- One size limit for the Hugging Face caches, about 2 GB by default, that you
  can change under Library maintenance, **Hugging Face cache**. Saved
  searches, repository file lists and model details count against it
  together, and when it is reached the oldest saved results are removed
  first. It replaces the search cache's 4 GiB limit, the unlimited file lists
  and the 256-record / 64 MiB limit on model details. Lowering it removes the
  oldest results at once and shrinks the search database file; an install
  still on the old 4 GiB default moves to the new default once. A model
  detail held back by a Hugging Face rate limit keeps its wait time.
- **Refresh** in Find models searches Hugging Face again instead of reusing
  the saved result (`search_hf_models` takes `refresh: true`).

- stable-diffusion.cpp installs and launches on Windows x64 and Apple
  silicon macOS. Its Windows and macOS variants are qualified by owner
  decision: Pumas's install, launch, health and stop handling verified in CI
  against a stub; never run on real sd.cpp or a GPU on these platforms. The
  `windows-2025` and `macos-15` Native QA legs check, with fixtures and no
  download, asset selection by OS, architecture and GPU against upstream's
  current and past asset names, extraction with `sd-server.exe` beside its
  DLLs and CUDA runtime, the command line Pumas builds, the refusals with
  their reasons, and start, health, restart and stop of a stand-in server's
  process tree. See
  [docs/runtimes/stable-diffusion-cpp.md](docs/runtimes/stable-diffusion-cpp.md#platform-qualification).

- Basalt version management: every published Basalt release is listed and
  any of them installs through the shared version manager, with no version
  pinned. A release without an archive for the host stays listed with the
  reason. Pumas drives each release by what it declares: its server
  requirements (`requirements.txt`, or `pyproject.toml` from 0.8), its slot
  flag and range (`--parallel` or `--max-running`), and no `--gpu auto`,
  which 0.5.7 and later refuse. Basalt now installs on Windows x64, Windows
  Arm64 and Linux Arm64 as well as Linux x64. A launch without cuBLAS 13 or
  the Visual C++ runtime the engine links is refused with what to install;
  Pumas installs neither. Linux x64 ran on an RTX 5090 Laptop GPU (v0.10.0,
  v0.5.7 and v0.5.6). On the other three platforms, Pumas's handling is
  verified in CI against a stub; it has never run on real Basalt or a
  Blackwell GPU there. See [docs/runtimes/basalt.md](docs/runtimes/basalt.md).

- Engines are matched on the model's task as well as its artifact formats
  ([#357](https://github.com/MrScripty/Pumas-Library/issues/357)). One
  backend answer matches the model's task (its library category, narrowed by
  the task tag it records, or a search result's pipeline tag) against the
  serving tasks each engine's plugin manifest declares. Run options, serving
  validation and Hugging Face search results share it. Search results gain
  `runtimeProviders` (every engine's verdict, with the refusal when it cannot
  run the result) and `servingTask` (the task matched on, or why it is
  unknown); run options gain an optional `serving_task`. A model with no
  category and no task a category covers is matched on format only, and the
  answer says so.
  The Find models rows show the engines that run a result as engine marks,
  labelled as format matches when the task is unknown.
  `compatibleEngines` is deprecated and unchanged.
- Each Hugging Face download choice reports `libraryModelIds`: the complete
  library models downloaded from the same repository that already hold it
  (a quant counts only as a whole token, so `Q6_K_L` never holds `Q6_K`).
  The Find models row marks such a choice as already in the library instead
  of offering it again, and asks again when a download of that repository
  finishes.

- Managed Ollama on Windows (x64 and arm64)
  ([#399](https://github.com/MrScripty/Pumas-Library/pull/399)). Its versions
  are offered there and its profiles launch as managed processes in a
  kill-on-close Job, as `ollama.exe serve` with `OLLAMA_HOST` set and an
  inherited `OLLAMA_MODELS` passed through. Each release is offered as
  upstream's standard zip for the host's architecture (on x64 it carries the
  NVIDIA CUDA, Vulkan and CPU runners), verified by its publisher digest;
  upstream's add-on zips (ROCm, MLX) are not offered. Pumas's install,
  launch, health and stop handling is verified in Windows CI against a stub;
  it has never been run on real Ollama or a GPU
  ([evidence/ollama-windows.json](https://github.com/MrScripty/Pumas-Library/blob/v0.9.0/launcher-data/plugins/evidence/ollama-windows.json)).
  The CI runners are x64: arm64 is covered by the archive selection tests
  only.

- A GGUF text model served by Strata receives its saved settings, as on
  llama.cpp. The Thinking Level reaches Strata's chat requests through the
  chat template variables Strata reads (`chat_template_kwargs`:
  `enable_thinking` false for Off, true for On, and `reasoning_effort` for
  Low, Medium and High), and every sampling setting is sent as its own
  field. A value the request states under any name Strata reads for it
  (`reasoning_effort`, `reasoning.effort`, a thinking budget,
  `max_completion_tokens`, `repetition_penalty`) wins. The settings editor
  lists Strata beside llama.cpp and Ollama.

- Failed runtime installs stay visible. Each version manager keeps its last
  failed install or repair attempt, with its reason, until another attempt
  starts or the user dismisses it; a cancelled attempt is not a failure.
  `list_runtime_installs` reports these in a new `failures` array (additive),
  and the new `dismiss_runtime_install_failure {app_id, started_at}` RPC
  clears one, with a reason when nothing matched. Downloads › Runtimes lists
  each failed attempt with the backend's reason and a Dismiss control, also
  after a reload or when the failure happened while another view was open
  (#282).

- The engine rail and the engine lists show the vLLM and SGLang marks instead
  of their monograms. Each SVG records its source revision, licence or usage
  terms, and what was changed.

- Managed Ollama on Apple Silicon Macs. Ollama profiles now launch as
  managed processes on macOS (arm64) and its versions are offered there, as
  on Linux. Intel Macs stay refused before any download with the existing
  reason; Windows stays refused with its reason. There is no Mac test host:
  the macOS CI legs are the evidence (`evidence/ollama-macos-aarch64.json`).

- `/v1/models` entries, and the connector listener's model list, carry an
  optional `device`: `cpu` or the GPU kind (`cuda`, `rocm`, `vulkan`,
  `metal`, ...) the model is served on, derived from the serving's device
  mode, device ID and llama.cpp runtime build; omitted when unknown. Community
  Tokens' ct-agent uses it to leave the GPU off the box card when every shared
  model runs on the CPU.

- `/v1/models` work labels gain `mesh_generation`: a trellis.cpp mesh model
  now lists it in `capabilities`, as other runtimes list theirs. Additive;
  existing labels and `operations` are unchanged.

- Sharing view for connector plugins (ADR 0017 section 6). A new Sharing
  place in the rail shows each connector's install (with the build stage, then
  the development source, repository, commit, licence and source link), the
  privacy notice whenever it is not current, enrolment with the confirmation
  code and its expiry, where the box token is kept, sharing with a draining
  stop and a "stop now", model and endpoint picks, the network options and
  live status from `/events/connector-updates` (now forwarded by the desktop
  bridge). The view only renders the backend's descriptors, eligibility and
  reasons.
- Connector supervisor (ADR 0017 sections 2, 3, 5 and 7). Pumas installs a
  connector by building its development source with the host's Go (never
  installed; the module proxy and `go.sum` only, scratch Go directories, a
  development receipt with the commit and digest), enrols the box with an
  invite after checking the keychain, keeps the box token only in the
  keychain, and runs the connector under its supervision: every launch
  configures it against a fresh connector listener and key, then runs it with
  its secrets on pipes. Sharing starts once the notice is accepted, the box is
  enrolled and an endpoint is allowed, even before a picked model is loaded;
  when models load or unload the listener is updated, and the connector polls
  its model list instead of a restart. Events are decoded and mapped to a closed
  state set, terminal exits are not restarted, stop and quit drain shared
  calls, and usage totals persist as counts. The connector's standard error
  is logged with its secrets redacted, and its last line explains a failed
  exit. New JSON-RPC methods:
  `get_connector_status`, `install_connector`, `start_connector_enrollment`,
  `cancel_connector_enrollment`, `accept_connector_notice`,
  `set_connector_sharing`, `set_connector_policy` and
  `remove_connector_enrollment`; `get_connectors` adds the notice and each
  connector's status; status changes stream on `/events/connector-updates`.
  The Community Tokens manifest's `run` no longer names `--engine`, and its
  evidence records the fork's integration head.
- Connector plugins (ADR 0017, section 1). Plugin manifests gain the
  `connector` kind: a supervised outbound process that exposes models Pumas
  serves to an outside network. Its strictly decoded `connector` section
  declares the network, the endpoints it relays, argv-template commands,
  secrets delivered on pipes, controls with declared defaults, an event map
  and stop signals. Release sources gain `git_source` (github.com only) with
  the `source_build` installer and `release.buildTools` (Go, its floor read
  from `go.mod`); this release decodes and validates them, and builds
  nothing yet. The Community Tokens manifest ships with its linux-x86_64
  evidence record. A connector never appears as an inference backend
  (`get_plugins`, `get_plugin`, runtime providers and engine lists leave it
  out). New read-only JSON-RPC `get_connectors` returns each connector's
  descriptor: network and what it discloses, endpoints with whether each is
  offered and why not (shared video is never offered), controls with their
  defaults (`vouched_only` on), secret ids and persistence (never values),
  sources and variants with this host's qualification.
- Prepared files of a model can be seen and removed. A runtime that keeps
  prepared copies of a model outside the library says so in its manifest
  (the `prepared_files` adapter part, `ProviderBehavior::keeps_prepared_files`);
  Strata is the first. New `get_model_prepared_files` lists each set with its
  runtime, GPU, plan (build and context) and size, and why it cannot be
  removed now when it cannot. New `remove_model_prepared_files` removes one
  set and reports the bytes freed, or refuses with a reason (`in_use` while
  an instance of the model is starting, loading, running or stopping from
  it, or a profile of that runtime runs a process on its GPU; `preparing` while a serve prepares or loads it; `not_found`). The
  model's details show "Prepared for Strata (GPU 1): 23.00 GB" with a
  "Remove prepared files" action; the next load prepares the files again.
- Installing a managed runtime now creates its default preset, so the engine
  can be picked in the Run panel right away. The preset uses the runtime's
  declared first provider mode and default device mode (the GPU where the
  runtime declares it first). Runtimes already installed with no preset get
  one at startup. Pumas creates it once per runtime: it never replaces or
  duplicates a user's preset and never brings back one the user deleted.
- `/v1/models` work labels are runtime-neutral. `capabilities` now carries
  the work label (`image_generation`, `video_generation`,
  `audio_transcription`, `speech_generation`, `text_embedding`, `rerank`)
  of every available capability on any runtime, not only Torch slots, and
  `operations` lists a Torch label too when it has no endpoint name.
  Availability of video and speech work follows the serving runtime's
  manifest: `serving_tasks` gains `video_generation`, `speech_generation`
  and `speech_recognition` (Torch declares all three, llama.cpp the speech
  pair), so a plugin such as sd.cpp declares video by its manifest rather
  than by a gateway special case. Existing labels and fields are unchanged.

- Connector listener and connector credential (ADR 0017 sections 2 to 4),
  the groundwork the connector supervisor uses. A connector's network
  credential is a new secret kind, `pumas-library.connector-token`, with the
  account `<plugin id>:<gateway origin>:<box>`, kept only in the OS keychain.
  `pumas-rpc` gains a per-connector listener on a random loopback port with a
  per-launch key: it serves only the shared models a profile serves now and
  the allowed endpoints (never `videos`), refuses tool-calling fields unless
  allowed and server-side integrations always, names models by their shared
  alias, returns results inline only, and pauses with 503 `box_busy` while
  any owner generation is in flight on `/v1`. `/v1` is unchanged. See
  [the pumas-rpc README](rust/crates/pumas-rpc/README.md#connector-listener).
- Default presets, and a new preset in the editor, start on a device mode the
  installed runtime build runs: a CPU-only Torch build gets a CPU preset, and
  a llama.cpp archive with no GPU backend gets no GPU preset. The backend
  reports it as `default_device_mode` on `get_runtime_providers`, with
  `default_device_mode_reason`; a runtime that records no device support keeps
  its declared order and says so. A build that runs none of the runtime's
  device modes gets no default preset, and the editor shows why.
- Plugin manifests (ADR 0014, phase 1). Each shipped runtime is now described
  by one reviewed manifest in `launcher-data/plugins/`, schema version 1,
  which `pumas-rpc` compiles in and checks at build and startup. Native
  consumers can read the registry through `pumas_library::plugins`
  (`PluginManifest`, `PluginRegistry`, `PluginId`, `PluginModeId`).
  `get_plugins`, `get_plugin` and `get_runtime_providers` return what they
  did, except as listed under Changed.
  - Pumas now serves the providers its manifests describe:
    `get_runtime_providers`, launch and serving read the projected registry,
    and the runtime-profile adapters take their capabilities from it.
    Library consumers can do the same with
    `PumasApiBuilder::with_provider_registry` and
    `RuntimeProviderAdapters::for_providers`.
  - `get_runtime_providers` gains `display_name`, `description`,
    `engine_image` (when the plugin ships one) and `provider_mode_labels`
    for each provider, so the desktop needs no label or icon tables.
  - A manifest may name a second image for the dark theme
    (`presentation.engineImageDark`, sent as `engine_image_dark`), for a
    mark whose colours suit only a light background. Strata now shows its
    own mark (MIT, from the Strata project) in place of its monogram, with
    one image per theme.

- A client of the OpenAI-compatible gateway can tell what is behind Pumas.
  Every HTTP response carries `Server: Pumas/<version>`. Each `/v1/models`
  entry adds `engine` (the runtime's name, such as `llama.cpp` or `ONNX
  Runtime`, and its installed version when Pumas launched it, each at most
  64 bytes), `capabilities` for every model (the OpenAI endpoints it can be
  called through now: `chat`, `images`, `transcriptions`, `speech`),
  `operations` (every other capability available now, such as
  `text_embedding`, `rerank` or `mesh_generation`) and `context_length`.
  Fields that are not known are omitted, and existing fields are unchanged;
  a Torch entry keeps its earlier label (`image_generation` and so on) first
  in `capabilities`. The names come from each provider's declaration and the
  model's own capabilities, not from per-model code.
- A saved GitHub API token (ADR 0016). **GitHub token** next to **Hugging Face
  sign-in** saves a token in the OS keychain to raise GitHub's rate limit for
  version listings; the additive RPC methods are `set_github_token`,
  `clear_github_token` and `get_github_token_status` (`token_source`
  `env_var`, `env_var_unusable`, `pumas_keychain` or none; `saved_token`;
  `token_store`). `PUMAS_GITHUB_TOKEN` still wins when set, even when its
  value is unusable (requests are then anonymous). The token is sent only to the
  GitHub API. Without a keychain, saving is refused with the reason.

- Parallel requests: Pumas now sets how many requests a runtime serves at once
  for a model, its slots, and reports them, so agent clients such as OpenCode
  can send several requests at once
  ([Parallel requests](docs/runtimes/parallel-requests.md)).
  - **Requests at once** appears in the run panel for a dedicated llama.cpp
    run. It appears on presets for the llama.cpp router, managed Ollama
    (`OLLAMA_NUM_PARALLEL`) and Basalt (`--parallel`, 1 to 8).
  - The text, default and context per request come from the backend.
  - A context length set for a dedicated llama.cpp run is now each request's
    own: `--ctx-size context × N --no-kv-unified`. Before, llama.cpp's 4
    automatic slots shared it, and concurrent requests that outgrew it all
    failed.
  - The default is up to 4 slots (llama.cpp's own automatic choice), as many
    as fit beside the model in free memory. The memory estimate counts their
    KV cache, except for sliding-window models, whose full-context figure is
    only an upper bound.
  - A count, the run's or its preset's, that does not fit is refused before
    launch with the memory it needs and how many fit. So are counts above
    llama.cpp's 256 slots.
  - Ollama and Basalt keep their own default of 1 (for Ollama, unless Pumas
    was started with `OLLAMA_NUM_PARALLEL`). The router keeps 4 shared slots.
  - `get_serving_status` reports each served model's `request_capacity`: the
    slots, the busy count, the context per request and the source. These are
    read from llama.cpp's and Basalt's `/slots` where they answer.
  - Additive API fields: `ModelServingConfig.parallel_requests`,
    `RuntimeSchedulerSettings.parallel_requests`, an optional draft on
    `get_model_run_options` with a `parallel_requests` plan and
    `context_bytes` per placement, and `preset_parallel_requests` on provider
    descriptors.

- Library volumes: the library can keep model files on more than one drive
  (ADR 0013). Register a folder on another filesystem under **Library
  maintenance → Library volumes**, then use **Move to …** in a model's details
  to move its weight files to that volume or back to the main volume, which
  holds the library's records. The model list stays one library: a row is
  marked only when its volume is offline or a move runs or stopped part way.
  The model keeps its ID, records, links and runtime routes: each moved file is
  replaced by a symbolic link to its verified copy, so apps and runtimes reach
  the model through the paths they already use. Moves copy, re-read and hash
  the copy, switch each file with one rename under the library lock, then
  remove the old copy; a move stopped part way is finished or undone at the
  next start. A volume is found by its filesystem identity, and while it is
  unplugged or unmounted its models stay listed as **Offline** ("Offline:
  <volume> isn't connected") with the reason. They are never deleted or
  forgotten, and they come back when the volume returns. Moves refuse, with
  the reason, too little free space, files with other hard links, unfinished
  downloads and offline volumes. A model whose files are on an offline volume
  can still be deleted; its copy there is removed when the volume is connected
  again. Files on an additional volume are removed only when no model links to
  them, and leftovers are listed under Library volumes with their path and
  size. If the volume registry is lost, adding the folder again restores the
  volume under its own ID. A copied library sees the original's volume offline
  and cannot take it over while the original still uses it; when the original
  cannot be checked, adding the folder is refused with the reason and can be
  confirmed as a take-over.
  Additive RPC methods: `list_library_volumes`, `register_library_volume`,
  `unregister_library_volume`, `move_model_to_volume` and
  `cancel_model_move`; a volume's `kind` is `primary` or `additional`.

- llama.cpp expert offload for mixture-of-experts models. When a GGUF whose
  own header declares experts (`<arch>.expert_count`) does not fit in the free
  GPU memory, a GPU or hybrid llama.cpp launch now keeps every layer on the GPU
  and moves only the routed expert weights of the first N layers to system
  memory (`--n-cpu-moe N`), which generates much faster than moving whole
  layers. N is chosen at each launch from the model's tensor table, the KV
  cache and compute buffers, and the memory free at that moment on the one GPU
  llama.cpp will see (the profile's device, or the only visible GPU); with
  several visible GPUs and no split, llama.cpp places the experts itself. The
  choice is in the launch log. A GPU placement that cannot fit even with every
  expert in system memory is refused with the memory it needs and the free
  memory of the GPU measured; a hybrid placement then leaves whole-layer
  placement to llama.cpp. A profile's device id now also sets
  `CUDA_DEVICE_ORDER=PCI_BUS_ID`, so CUDA numbers GPUs as nvidia-smi does. The
  device margin, minimum fitted context and physical batch are the values in
  the launch arguments, else the profile's (new optional `fit_target_mib`,
  `fit_min_context` and `ubatch_size`, in the profile editor too; a zero
  batch or context counts as unset), else the installed llama.cpp build's
  own defaults from its `--help`, and are passed to llama.cpp explicitly
  (`--fit-target`, `--fit-ctx`, `--ubatch-size`) so both size the placement
  with the same values; a build without them keeps its own placement. The new
  optional `cpu_moe_layers` on a runtime profile's device settings (and on a
  serve request's config, and in the profile editor) fixes N instead. A
  profile that sets its own number of GPU layers keeps layer offload. A GGUF
  header with an out-of-range block index, block count or alignment is
  refused, and its attention sizes cannot overflow the estimate.
- Importing a truncated copy of a published file completes it instead of
  downloading the whole file again. Planned against the repository it is
  claimed from (`plan_model_import` with `repo_id`), the file is listed
  `truncated` with the bytes reused from disk and the bytes to fetch
  (`reused_bytes`, `fetch_bytes`, and "N GB on disk reused, M GB to fetch"
  in the plan's reasons). Consent covers only the rest. The import resumes
  the download after the local bytes (a copy of them; the original is never
  touched), and the published SHA-256 checks the assembled file. If the local
  bytes were not the file's start, they are discarded and the file is
  fetched whole, with the reason as a notice on the download.
- Download progress carries `notices`: non-fatal events, such as a file
  whose bytes on disk were not its start being fetched whole. A notice is
  never a failure (that is `error`), it is kept with the saved download
  across pause, resume and restart, and the library row shows it.
- Strata from its official releases (ADR 0012): the versions list shows
  `Niko1221/Strata`'s releases, and an install reads the release's update
  feed, downloads its headless Control package and every engine package that
  fits this computer's GPU and driver (each checked against GitHub's
  published SHA-256 and the feed's), and has Strata's own
  `components install-file` check each engine's signature and files. Nothing
  is compiled. One Strata server per model serves chat through the gateway,
  streaming the experts that do not fit in VRAM or RAM from the model files;
  Strata identifies the model from its files and prepares it at the first
  serve, offline.
- Multi-component models: a model records which file fills each of its
  runtime's component slots (`set_model_components`, `get_model_components`,
  `clear_model_components`), from its own package or from another library
  model, so a shared component is stored once. A runtime plugin registers its
  slot vocabulary; the record is checked when it is set and resolved again at
  every launch, and a missing package or file is named.
- Speech output: the new `speech_generation` capability turns text into
  audio (`pcm_s16le` or `pcm_f32le`, with its sample rate in the result).
  llama.cpp models that declare speech output, such as LFM3-Audio and
  LFM3-Omni, speak through llama.cpp's `/tts` with the voices their session
  lists; Torch speaks with text-to-waveform models such as MMS-TTS (VITS).
- Speech recognition on more runtimes: `audio_transcription` now runs on
  llama.cpp models that take audio (through llama.cpp's own transcription
  route) and on any Torch speech-to-text or CTC architecture the installed
  Transformers implements, such as Whisper, instead of Cohere ASR only. Which
  task a Torch audio model loads for comes from its recorded task, or from its
  architecture when none is recorded.
- Audio in any format the host's FFmpeg reads: every audio input, part or
  clip may be a file (`encoding: "file"`), such as MP3, Ogg Vorbis or Opus,
  FLAC or WAV, which Pumas decodes to PCM before any runtime sees it.
  `/v1/audio/speech` answers `wav` or `pcm` without FFmpeg and `mp3`, `opus`,
  `flac` or `aac` with it. Without FFmpeg, WAV still works and other formats
  are refused with a reason naming FFmpeg.
- Speech voices come from the runtime or the model's own files: llama.cpp's
  voice list, or a package's `voice_aliases`, `voices` list or file, speaker
  map or `voices/` directory. Torch multi-speaker models take the speakers
  they declare. KittenTTS voices are read from the package rather than a list
  in Pumas; a package that declares none offers only its default voice.
- OpenAI-compatible `POST /v1/audio/transcriptions` and
  `POST /v1/audio/speech`, and the JSON-RPC methods
  `run_model_operation`, `get_served_models` and `get_model_capabilities` for
  the desktop. Models that cannot transcribe or speak say why on their
  capability descriptors.
- `get_runtime_providers` reports each engine's artifact formats, serving
  tasks, which modes start on the first request, and which serve-request
  fields each mode accepts per load. New `get_model_run_options` answers,
  for one library model, which engines can run it (with the refusal reason
  for the rest) and how much GPU and system memory each placement would add
  against the memory free now. The estimate covers the weights only and
  says so.
- Import a model straight from an S3 bucket: give `s3://bucket/prefix` and
  Pumas lists it, recognises a GGUF, safetensors, diffusers or ONNX model from
  its files, and downloads and publishes it into the library (RPC
  `start_s3_prefix_import`). It works with AWS S3 and S3-compatible stores
  (MinIO, Cloudflare R2, Backblaze B2, Wasabi, Ceph) using path or
  virtual-host addressing, custom endpoints and regions, and follows an AWS
  bucket's real region. Credentials can come from the standard AWS chain
  (environment, shared profile, SSO, instance metadata), a named profile,
  keys typed for one import, or none for public buckets; Pumas never stores
  them. Large files download over several parallel ranged connections and
  continue from where they stopped after a dropped connection. Files are
  checked against the store's SHA-256 checksum when it has one and otherwise
  hashed as they arrive. Refusals now say why: access denied, wrong secret,
  expired key, wrong region, clock skew, missing bucket, throttling or no
  credentials found.
- S3 import is now built into every release (desktop, inference-disabled and
  headless). Before, shipped builds answered every S3 request as unavailable.
- An S3 import now publishes exactly what a Hugging Face download of the same
  files publishes. The model type, task, license and card come from the files
  and the package's own `config.json` and `README.md` card, so packages the
  first S3 import refused, such as VITS text-to-speech and Stable Diffusion
  with a classic CLIP tokenizer, now import. A package without a card records
  the card as absent.
- S3 imports take the same optional `model_type` and `pipeline_tag` hints as a
  Hugging Face download (`start_s3_prefix_import`, `start_s3_source_import`).
  A GGUF embedding model with no card, for example, lands as an embedding
  model when asked for `embedding`/`feature-extraction`; a task the package's
  own card declares still wins, and the record keeps the requested values.
- Saved S3 sources (RPC `create_s3_source`, `list_s3_sources`,
  `update_s3_source`, `delete_s3_source`, `start_s3_source_import`). Access
  keys are stored only in the OS keychain (Keychain, Credential Manager or a
  Secret Service such as GNOME Keyring); the rest of the source is ordinary
  Pumas configuration. Where no keychain exists, saving a key is refused with
  the reason, and profile, credential-chain and one-import keys still work.
- Typed model operations accept video parts in chat messages
  (`{"kind":"video","encoding":"mp4"|"webm","data_base64":...}`) for models
  whose runtime declares video input. Pumas checks the clip's container
  signature and leaves decoding and frame sampling to the runtime. A video
  part sent to a model without video input is refused, naming what the model
  accepts. llama.cpp serves video for GGUF vision models such as Qwen3-VL,
  using the host's FFmpeg; when `ffmpeg` or `ffprobe` is missing, video is
  reported unavailable with that reason. Discovery also lists the new `video_generation` and
  `mesh_generation` capabilities, the `mesh` modality and the `prompt` input;
  until their runtime adapters land they are reported unavailable with
  `unsupported_adapter` ([ADR 0010](docs/adr/0010-video-and-3d-modalities.md)).
- Video generation through Torch for diffusers video pipeline packages, for
  example LTX-2.3 in SDNQ int4 on a 24 GB GPU: `video_generation` takes a
  prompt, and a conditioning image when the installed diffusers has an
  image-to-video pipeline for the package. It reports the pipeline's size and
  frame rules as bounds, accepts optional `steps` and `guidance`, can stream
  per-step progress, and returns the clip as a generated artifact. Packages
  that declare their quantization (SDNQ, bitsandbytes, torchao and others)
  load quantized; Torch installs now include `sdnq` and PyAV (`av`). The clip
  is encoded with the host's FFmpeg. Generated artifacts are listed,
  downloaded and deleted through `/v1/artifacts`, and are evicted by age and
  total size (`PUMAS_GENERATED_ARTIFACTS_MAX_BYTES`,
  `PUMAS_GENERATED_ARTIFACTS_MAX_AGE_SECONDS`; by default one tenth of the
  volume and 30 days), with each eviction reported.
- Image-to-3D generation through trellis.cpp, a new managed native runtime
  (`trellis-cpp`): its current releases install through the version manager
  (CUDA 13, CUDA 12 for Pascal/Volta, Vulkan and ROCm builds, the one that
  fits the GPU listed first; no macOS build exists). A `trellis_cpp` runtime
  profile serves an `image-to-3d` model such as the TRELLIS.2 GGUFs, and
  `mesh_generation` turns an image into a textured GLB mesh in the artifact
  store, with its vertex and face counts. Options are `resolution`
  (512/1024/1536), `seed` (random and reported when omitted),
  `background_removal`, `uv_unwrap` and `texture_format`. Streamed requests
  report the runtime's pipeline stages as progress. trellis.cpp runs one
  generation at a time, so a second request is refused as busy, and a
  cancelled generation restarts the runtime. The runtime is also restarted
  after a generation that leaves it above `PUMAS_TRELLIS_MAX_RSS_BYTES` of
  memory (by default half of the host's memory). Serving refuses an NVIDIA
  driver too old for the build's CUDA version, with the official download.
  `/v1/served-models` and `/v1/capabilities` report the license the library
  records for each model. It serves on Linux and Windows (upstream's
  Windows zips); on macOS it is refused with the reason.
- llama.cpp runs as a managed runtime on Windows (x64) and macOS (Apple
  silicon), in both dedicated and router mode, as it does on Linux. Pumas
  installs upstream's current release:
  - on Windows, the CPU, Vulkan, ROCm, CUDA 12, CUDA 13 or SYCL zip;
  - on macOS, the arm64 build, listed as `+metal` because it runs on Metal.

  Pumas starts, restarts and stops the server, and serves through it. On
  macOS, a watcher in the server's process group ends the group if Pumas
  crashes, so no `llama-server` is left running. Windows uses its
  kill-on-close Job for this. Model and projector paths, and the paths in the
  router's preset, reach the server in plain form, never as `\\?\` paths.
  Ollama and Basalt are still not launched there; their refusals now say why.
- Choosing a CUDA build of Torch on a computer whose NVIDIA driver is missing
  or too old is refused before anything downloads, with the reason (the CUDA
  version the build needs and what the driver supports) and NVIDIA's driver
  download page. The driver belongs to the operating system: Pumas names it
  and links it, and never installs it. The refusal is a new `host_driver`
  reason with a `hostDriver` object on the `preview_torch_runtime` result.
  On macOS a CUDA build is refused with its reason instead of a generic
  "invalid selection" error.
- The Torch runtime probe reports Metal (MPS) on Apple silicon as its own
  `mps_tensor` capability, with a reason when it is unavailable.
- Automatic Torch installs on Windows now use an NVIDIA GPU, as on Linux.
  They try the CUDA builds the installed driver supports, newest first, then
  the CPU build. When the driver is missing or too old, only the CPU build is
  tried, and the selection says why and links NVIDIA's driver download. The
  `preview_torch_runtime` result for `build: "auto"` lists the builds it will
  try (`preview.automatic`).
- Every Torch install now includes `compressed-tensors`, so NVFP4 and FP8
  compressed-tensors models (for example Qwen3-Embedding-8B-NVFP4) can load.
  A Torch runtime installed before this change still refuses such a model,
  and the reason now says to install that Torch version again to add it.
- When a platform has no wheel for `sdnq` or PyAV (`av`), only that package
  is left out, with its reason, and Torch image support keeps everything
  else. Before, a missing image package left out all image support. The
  runtime probe reports each of these packages separately (`sdnq_backend`,
  `video_io`).
- Library consistency check: the JSON-RPC methods `check_library_consistency`
  and `repair_library_consistency` (`{"dry_run": true|false}`, required)
  report models stored under a category their record or files do not state,
  empty directories, index rows without a model and completed downloads that
  name no model. The repair moves each misfiled model through the
  reclassification path and removes empty directories; a dry run only
  reports the plan. See the
  [library consistency contract](docs/contracts/library-consistency-v1.md).
- Try a running model in the desktop: the run panel of a served model offers
  what its capability descriptors declare, with their inputs and options.
  Speech to text takes an audio file in any format the host's FFmpeg reads
  and shows the transcript; text to speech offers the model's own voices and
  output formats and plays the result; video plays the generated clip; 3D
  takes an image with the mesh options the runtime declares and saves the
  GLB; rerank and embed show their results. Every refusal shows its reason.
  Capability descriptors add `option_choices` (named-value options such as
  trellis.cpp's `background_removal`, `uv_unwrap` and `texture_format`) and
  a `default` on option bounds (a video pipeline's own size, frames and rate).
- The Torch install panel shows the automatic build plan before installing:
  the builds it will try in order, and when it can only use the CPU build,
  why, with the NVIDIA driver state and download link.
- Saved S3 sources in the desktop: add, edit, remove and import from them,
  with the optional model type and task hints. The panel shows whether the OS
  keychain is available and whether it holds a source's keys, never the keys.
  Refusals, including a failed import from a saved source, show their reason.
- Source lookup in the desktop: each imported model's lookup answer, the
  candidates of an ambiguous match to confirm, models with no source found
  with when and why, and a manual retry. `get_source_lookup_status` adds
  `records`, the answer every library record holds, whichever session or
  request recorded it.
- An unavailable capability descriptor now says why in words: availability
  adds `detail` next to its `reason` code, and the desktop's Try panel shows
  it. The running card names the preset serving a model and its runtime
  version instead of the preset's internal ID, and the Torch install flow
  uses the desktop's calm design.
- Generated files in the desktop: the videos and meshes the artifact store
  keeps, its size and age limits (or why one is not in force) and recent
  evictions, with play, save and delete. New JSON-RPC methods
  `list_generated_artifacts` and `delete_generated_artifact`.
- `PumasApiBuilder::with_model_library_watcher(bool)` turns off the file
  watcher that reconciles the model library in the background (on by
  default), for a host that drives the library itself and needs consecutive
  operations to see only its own changes.
- Preset options declared by runtime plugins: a plugin manifest's
  `placement.presetOptions` lists launch options (a flag, or a choice of
  values) with the arguments each value adds, the device modes each applies
  to, and the component slots a value runs on the CPU. `get_runtime_providers`
  reports them as `preset_options`, a runtime profile stores the chosen values
  in `options`, the preset editor shows those for the preset's mode and device
  mode, and saving an undeclared option or value, or one for another device
  mode, is refused with the accepted ones. stable-diffusion.cpp runs a model
  GPU only, split (weights in RAM, loaded onto the GPU per component within
  the free GPU memory) or CPU only (device mode CPU: `--backend cpu` with the
  GPUs hidden), and declares the text encoder and VAE on the CPU, the attention
  kernel, tiled VAE decode and memory-mapped weights. Automatic placement
  leaves the components a preset runs on the CPU out of what it fits in GPU
  memory.
- stable-diffusion.cpp image and video requests take the model's saved
  inference settings (seed, inference steps, guidance scale, frame rate) for
  options the request leaves out.
- stable-diffusion.cpp as a managed runtime (ADR 0011), declared by its plugin
  manifest (`launcher-data/plugins/sd-cpp.json`, ADR 0014) with
  `image_generation` and `video_generation` work: install upstream's
  current builds (Linux CUDA from upstream's container image with NVIDIA's
  CUDA 12 wheels, Vulkan, ROCm and CPU zips; Windows CUDA 12 with its runtime, Vulkan, ROCm and CPU; macOS
  Metal), with a refusal naming the library and versions when the host's C or
  C++ runtime or NVIDIA driver is too old or a build would load a library it
  does not ship, and serve one `sd-server` per model. Its plugin registers
  its recipe slots as component slots (`runtime: "sd-cpp"` with a `recipe`),
  so a shared VAE or text encoder is stored once; serving checks the record
  against the runtime's own recipe and names any missing slot.
- `image_generation` accepts a `prompt` with one reference image for models
  whose runtime declares editing, and stable-diffusion.cpp video models
  generate text-to-video and image-to-video clips with sound when they declare
  an audio VAE; the descriptor then lists `audio` among the outputs. The
  desktop "Try it" panel offers image generation and editing.
- stable-diffusion.cpp generation options: `steps`, `guidance`,
  `sampling_method` and `scheduler` for `image_generation` and
  `video_generation`, with the samplers and schedulers the installed build
  offers reported as `option_choices`, refused with the offered list
  otherwise, and offered in the **Try it** panel. MiniMax-H3-Image (text to
  image and reference-image editing) serves through its upstream recipe from a
  component declaration.

### Changed

- Installer messages shared by several runtimes take the runtime's name from
  its plugin manifest, as the version manager's already do, instead of from
  two tables in the code. No message reads differently
  ([#386](https://github.com/MrScripty/Pumas-Library/issues/386)).
- Hugging Face cache results no longer expire after 24 hours, or at any age.
  A saved search, file list or model detail is reused until the size limit
  removes it, you refresh it, or a newer search shows the repository changed.
  Offline records report `freshness: "fresh"` with no end time.

- When several variants of a plugin target the host, Pumas uses the first
  qualified one, in manifest order. Community Tokens lists its release
  variant first, so a release install takes over from the Linux x86_64
  source build of upstream `main` once the release variant is qualified.
  Until then Linux x86_64 keeps sharing from the source build.

- Strata installs and serves on every platform it publishes packages for:
  Linux x86-64 and ARM64, Windows x86-64 (NVIDIA) and macOS on Apple silicon
  (Metal). Pumas picks each platform's Control archive and engine packages
  from the release's feed, starts Control from its own launcher there, and
  keeps Strata's Windows folders inside Pumas's state. Only Linux x86-64 has
  run live. On Windows and macOS, Pumas's handling is verified in CI against
  a stub; on Linux ARM64 only the package selection is checked, as no CI
  host is ARM64. None has run on real Strata or a GPU there. AMD GPUs are
  detected on Linux and their HIP build chosen, but refused with the reason
  until ROCm support lands
  ([ADR 0012](https://github.com/MrScripty/Pumas-Library/blob/main/docs/adr/0012-strata-runtime.md),
  [guide](https://github.com/MrScripty/Pumas-Library/blob/main/docs/runtimes/strata.md)).
- Strata's Linux variant is qualified on its own evidence record,
  [`evidence/strata-linux-x86_64.json`](launcher-data/plugins/evidence/strata-linux-x86_64.json),
  instead of the legacy platform table.
  The record is a live run of official Strata v0.2.38, the newest release,
  installed and served through Pumas. It sits beside the earlier fork
  source-build run and the v0.2.31 run. The plugin still lists every official
  release and pins none. [ADR 0012](docs/adr/0012-strata-runtime.md) and the
  [Strata guide](docs/runtimes/strata.md) now say where Loop stands: official
  builds compile the loop-adapter flags into the Qwen4-35B-A3B engine only, so Looped Qwen3.8-Flash-Next is not available,
  and Pumas offers no Loop yet.

- Plugins come only from the manifests compiled into Pumas (ADR 0014). A
  launcher root's `launcher-data/plugins/*.json` is no longer read, so editing
  it changes nothing.
  - `get_plugins` lists exactly the compiled-in plugins: builds without
    Basalt no longer list it even if a `basalt.json` sits in the launcher
    root, and `get_plugin("basalt")` reports it not found there. Plugins with
    the same `sidebarPriority` are listed in registry order (trellis.cpp
    before Basalt, Torch before Strata) instead of an arbitrary one.
  - The `darwin-amd64` `platformAssets` entries of Ollama and llama.cpp are
    gone: Pumas ships for Apple Silicon only.
  - `check_plugin_health` and `call_plugin_endpoint` reach the runtime Pumas
    runs for the plugin (the default profile's, else the most recently
    started) or the saved local address of the plugin's default profile,
    instead of `localhost:{defaultPort}`. With neither, health reports not
    healthy and the call is refused, each with a `reason`.
    `check_plugin_health` also returns the `profileId` it probed.
  - A managed launch refused on Windows or macOS now lists the runtimes
    "supported there", and Basalt's Windows reason reads as a plan.
  - A runtime profile whose launch strategy is in-process is refused with
    the reason: no runtime runs inside the Pumas process any more. The
    in-process types stay, deprecated, for library consumers.
  - When a compiled-in manifest is refused, `get_plugin`,
    `check_plugin_health` and `call_plugin_endpoint` report the plugin as
    unavailable with the manifest's reason, not just as not found.
  - The desktop takes provider names, mode labels and engine images from the
    backend (`get_runtime_providers`) instead of its own tables. The engine
    images look as before, apart from Strata's new mark; a provider the
    backend gives no image keeps its monogram. The library-only build has no provider registry, so its
    inference-settings notes name runtimes by id (`llama_cpp`).
- Torch qualification is now recorded as evidence, not shown as a status
  label (ADR 0014, phase 1). The `qualification` field of
  `preview_torch_runtime`'s preview and of each `installed` runtime in
  `get_torch_runtime_options` changes meaning: it is now always `qualified`,
  meaning supported (offered for install and launch), and no longer implies
  that the version matches a verified record. `unverified` is deprecated and
  never sent; it stays in the `TorchRuntimePreviewQualification` enum so typed
  consumers still compile. Both `qualification` fields are deprecated: read
  the new optional `evidence` field instead. On an installed runtime it names
  the verified record (`tag`, `build`, `python`, `extras`, `verifiedOn`,
  `scope`) its installed packages match; on a preview it is present only with
  `verified_versions`, naming the record whose versions the install pins. It
  is omitted when there is no record. The GUI no longer shows "Unverified
  release" or a qualification in the installed summary; an installed version
  whose packages match a record shows that record, and others show nothing.
  New installs no longer write `"qualification": "not verified by Pumas"`
  into `runtime.json`; nothing read it, and older installs load unchanged.
- Gateway answers name the model the way the client did. A chat, completion
  or embedding answer from a proxied runtime (llama.cpp, Ollama, Basalt)
  carried the runtime's own name for the model, such as its library ID or file
  path, in `model`; it now echoes the ID the request used and `/v1/models`
  lists, as OpenAI-compatible servers do, in every streamed `data:` event too.
  Only `model` changes; every other field keeps its bytes and order.
- An image request naming a model that does not generate images (a llama.cpp
  chat model, say) is refused 400 `unsupported_model` with
  `model "<id>" does not generate images; it serves <what it serves>`. Before,
  it got `invalid_request` "Unsupported or invalid image request fields" when
  the request carried a field the image contract does not take, or
  `endpoint_unavailable` naming the provider otherwise. That field refusal
  now also names the field.
- Pull request CI runs only what a change can affect, so reviews no longer
  wait hours for macOS runners. A docs-only pull request runs only the cheap
  checks; a frontend-only one (`frontend/`, `electron/`,
  `packages/desktop-contract/`) skips the Rust, native and llama.cpp jobs; and
  the macOS legs of the native jobs run on a pull request only with the
  `ci:macos` label or a macOS-sensitive path. A new push cancels the pull
  request's stale run. Skipped jobs count as passing, so the Build run still
  concludes `success`. Pushes to `main`, tags and manual dispatches, including
  release candidates, run every job as before, macOS included
  ([Pull request job selection](docs/DEVELOPMENT.md#pull-request-job-selection)).
- Basalt's install steps that run a child process (its server Python setup)
  no longer have fixed 60 s / 600 s deadlines: their length depends on the
  host and the network, and cancel and shutdown still stop them.
- One secret store for all of Pumas (ADR 0016): the Hugging Face token, a
  saved GitHub token and S3 source credentials are kept only in the OS
  keychain (`pumas-library.<kind>`), never in a plain-text file. The Hugging
  Face token is resolved from the Pumas keychain entry, then `HF_TOKEN`, then
  the Hugging Face CLI login (now found where `huggingface_hub` keeps it,
  honouring `HF_TOKEN_PATH`, `HF_HOME` and `XDG_CACHE_HOME`); `token_source` gains `pumas_keychain` for a
  token Pumas saved, and `pumas_config` now means only the plain-text file of
  an earlier Pumas that could not be moved into the keychain yet.
  `get_hf_auth_status` gains the additive fields `token_store` (whether a
  token can be saved here, with the reason when not), `legacy_token_file`
  and `pumas_token_saved` (whether signing out removes a token Pumas keeps,
  even one Hugging Face rejects).
  Without a keychain, `set_hf_token` is refused with the reason and the
  alternatives (`HF_TOKEN`, `hf auth login`) instead of writing a file. S3
  saved sources keep their keychain entries unchanged. On macOS and Windows a
  keychain error (for example a cancelled prompt), and on Linux an operation
  the reachable Secret Service fails or refuses, is now refused as "the OS
  keychain could not complete the request" instead of "no OS keychain is
  available", and a platform without keychain support is refused as having
  no OS keychain.
- The OpenAI-compatible `/v1/*` routes bound their in-flight requests apart
  from the desktop's. Up to 123 gateway requests run at once (the 256 open
  connections less the desktop's own request, retention and event-stream
  bounds); a streamed response or download counts until it ends. Inference
  requests and artifact transfers (`/v1/artifacts*`) have separate bounds, so
  slow artifact downloads never refuse inference and the other way round:
  artifact transfers have half the headroom beyond a full set of 64
  generations (29), inference the rest (94). Beyond its bound a request gets
  503 `gateway_capacity` with `Retry-After` at once; the message says which
  bound is full. Before, each `/v1` route queued its 65th concurrent request
  without saying so.
- A partial download in the model library now shows the same stopped
  progress bar as a paused download, in place of the "Partial download, 42%"
  warning: the percentage when the total is known, otherwise the bytes on
  disk, otherwise a bar with no number. Hovering it shows the reason, and a
  partial that cannot be resumed is marked beside the bar. The model catalog
  reports a partial artifact's bytes on disk additively as
  `artifact.downloadedBytes`.
- Saved inference settings now apply on every runtime Pumas serves, not only
  Basalt: llama.cpp and Ollama (GGUF text and vision-language models) and
  Torch (diffusers text-to-image and video). A value the request sets always
  wins; a blank saved value leaves the runtime's or model's own default. A
  Thinking Level is offered when the model's GGUF chat template reads
  `enable_thinking` or `reasoning_effort`, with the levels the template
  takes. Min P, presence penalty and frequency penalty are new settings. The
  editor shows the schema the backend returns, with the runtimes that receive
  each setting and the reason a runtime does not; GPU layers and context
  length are set only as run options. `get_inference_settings` adds
  `applied_by_pumas` and, for applied settings, `blank_means` and `runtimes`
  (additive). `update_inference_settings` on a model whose settings Pumas
  applies refuses, with the setting and reason, duplicates and values outside
  a setting's range or choices; it accepts settings as
  `get_inference_settings` returns them. Keys the model's runtimes do not
  take (such as an old `gpu_layers`) are stored for other apps, as before
  (Basalt previously refused them), removed by submitting them with a null
  value,
  listed by `get_inference_settings` as received by no runtime, and not
  applied. A save replaces only the settings it submits. Values import wrote before this release are read as
  blank, and a stored value a setting cannot take is shown blank and kept
  until a value is saved for that setting. Other
  stored values, such as a top P of 0.95, now reach the runtime. The Torch
  sidecar advertises `image_sampling`; video slots report `sampling_options`.
  See [Saved inference settings](docs/runtimes/inference-settings.md).
- The Library header is one row. The filter chips became one **Filter**
  popover (All, Running, Downloading and each model kind, with counts); the
  filter in effect shows as a small chip that clears it. **Import** is one
  menu with **From files…** and **From S3…**. The header's **Find models**
  button is gone, since the rail already has it. **Library maintenance** moved
  from the bottom of the list to its own page, opened from the wrench on the
  Library header. Ollama, llama.cpp and ONNX Runtime show their own marks in
  the rail, drawn in the theme's text colour.

- Linking a model into an app no longer silently copies the whole file when
  neither a symbolic link nor a hard link works across filesystems: the link
  is refused with the reason. A model whose files are on another library
  volume is only linked by symbolic link.

- A runtime install or repair started while another of the same runtime runs
  is now refused at once, with a reason naming what runs (or that it is
  stopping after a cancel request), instead of waiting behind it. This holds
  for every client of `install_version` and `repair_version`. The desktop
  lists runtime installs in progress with the downloads (the new additive
  `list_runtime_installs` RPC), so an install stays visible after navigating
  away or reloading.
- Torch image generation is generic: any Diffusers image package loads from
  what it declares (its `model_index.json` pipeline and component classes,
  each component's `quantization_config`, its weight variant and its pipeline
  call defaults), with placement from the preset, including the CPU. A
  package of single-file transformers, such as Nunchaku SVDQuant, loads over
  the base pipeline its record declares (`base_model`), and the Nunchaku
  backend decides which precision a GPU runs. The sidecar load type for
  images is now `diffusers-image`. The fixed GPU-memory and system-RAM floors
  are gone; a refusal names the actual requirement.
- In `get_torch_runtime_options`, `installed[].capabilities[].name` reports
  `svdquant` for the Nunchaku extra's backend where 0.8.2 reported
  `nunchaku_z_image`, and no longer reports `flux2_klein`.
- A request for `pcm_s16le`/`pcm_f32le` output to a model that cannot speak
  is now refused with `capability_unavailable` and the reason, instead of
  `unsupported_modality`.
- The 0.8.0 explicit S3 imports (`import_s3_model`,
  `import_s3_conditional_model`, `import_s3_conditional_bundle`) and the
  `import_acquired_*` library calls now classify and record a package through
  the download pipeline, like a Hugging Face download or an S3 prefix import.
  The fixed allowlist of model types, layouts and member formats is gone:
  packages it refused (no `tokenizer.json`, an unlisted Transformers model
  type, package code, an ONNX graph it could not parse, a GGUF with a
  projector) now import, and their records carry the task, license, card and
  code the files declare. Signatures, receipts and reconciliation are
  unchanged. An incomplete shard set, a primary that is not a weight file or
  whose header cannot be read, and a pickle without acknowledgment are still
  refused, each with its reason. A diffusers bundle without a task tag
  records `text-to-image`, as a Hugging Face download does.
- New calm desktop GUI. The window has a title bar with search and the
  Pumas API address, a rail of places and engines (the ring shows whether
  an engine is installed, stopped or running, and its memory share), one
  main view, and a memory band with a segment per loaded model in its
  engine's colour. Running a model is one guided panel: choose the engine
  (engines that cannot open the model say why), where it runs with a memory
  fit check, and the context length; more settings fold away. Each engine
  has its own page with what it has loaded, which library models it opens,
  presets and versions. Light and dark themes follow the system until you
  pick one. Hold-to-delete also works by holding Space or Enter.
- A local import can now be a download whose bytes are already on disk.
  `plan_model_import` searches backwards from the files to the repository,
  revision and files they came from: GGUF embedded metadata, the original
  file names and Hugging Face search nominate candidates, and a candidate is
  confirmed only when every weight file equals a published file by SHA-256.
  `start_source_import` then runs the download of that source with the
  local bytes in place, so the record is the one a download makes (repo,
  revision, Hugging Face evidence, task, license, model card, artifact ID).
  Files the local copy lacks, such as the model card or config, are fetched
  only with consent, and are named when it is withheld. The import wizard
  offers this for verified files.
- `reidentify_imported_models` re-identifies existing imported records in
  place, from their recorded digests and original file names. It is a dry
  run unless asked otherwise and applies only byte-confirmed sources.
- The desktop contract (`@pumas/desktop-contract`: the generated wire types,
  decoders and validators the frontend and Electron share) is generated during
  each build from the `pumas-rpc` export and `electron/contracts/`, and ships
  inside the desktop bundles as before. The repository no longer carries the
  generated files. `pnpm install` generates them, and every frontend and
  Electron build, lint, typecheck and test script regenerates them when their
  inputs have changed, so UI builds now need the Rust toolchain. CI generates
  the contract once and the packaging jobs on Linux, Windows and macOS reuse
  those files. `check:desktop-contract` now checks that generation is
  deterministic and free of host paths instead of comparing a committed copy.
- Updated `sha2` to 0.11. SHA-256 values in library metadata, install
  records, cache and workspace names and API fields keep their exact
  lowercase hex text, so existing data reads the same.
- Find models shows each Hugging Face result as a calm row, like the
  Library's. The row shows the kind, name, developer, formats,
  quantizations, size, downloads, update date and the engines that load its
  formats. Up to three single-file choices each get a button with their
  size. Every choice, **All files** and multi-file groups stay in the
  download menu, which loads exact details when first opened. A download
  shows the same progress bar, pause, resume or retry, and hold-to-cancel as
  a Library row. The search's refusals, a retry and the Hugging Face sign-in
  for a gated repository show under the row.
- The Community Tokens connector follows the rebuilt ct-agent at the fork's
  `pumas/integration` head (its ADRs 0030, 0031 and 0038). Pumas no longer
  sends it SIGHUP when the shared models change: ct-agent polls the
  connector listener's `/v1/models` itself. If a connector has not exited
  10 seconds after its drain signal, Pumas now stops its process tree, as it
  already did after an abort, and the stop reports `killed_at_stop_bound`.
  The Windows variant is now real but `planned`: `ct-agent.exe`, built from
  the same source, reads its secrets
  from inherited pipe handles whose values `--token-fd` and
  `--engine-key-fd` name, runs in a console process group of its own, and
  drains on `CTRL_BREAK_EVENT`; an abort ends its process tree. Connector
  manifests gain an optional `stop.drain.windowsEvent`, which a connector
  with a Windows variant must declare. Sharing stays unavailable on Windows,
  with its reason, until a Windows host records its evidence. The source
  build now finds `git.exe` and `go.exe` on Windows.
- The Community Tokens connector builds ct-agent from upstream
  `economyofwisdom/communitytokens.org` at `main`, not from the fork's
  integration branch. Its evidence records the tested commit, 6da5cb9 (the
  agent of e7ce08f with its version raised to 0.1.13), which served real
  llama.cpp completions from the library through a local gateway. Upstream
  main's flags, event types, fields and 14 error codes are those the
  manifest already used. The privacy notice now also names
  the computer's name and its hardware (chip, memory, GPU, OS), which
  ct-agent sends with every enrolment and start, so the notice is shown
  again for acceptance. A connector's `totals` now include the running
  session, which was counted only once sharing stopped. When ct-agent's run
  or enrolment ends with an error line, such as `box_disabled`, that error
  and its code are
  what the status shows, not the last line it logged on standard error; a
  retryable error stays shown while the connector restarts.
- Sharing shows a connector as an engine page, with much less text. Before
  install it shows the same "not installed" block as an engine. Its build
  uses the Downloads progress bar, with the stage in words and its step
  (`install.step` and `install.steps`, new in the status). Once installed,
  the header has the connector's mark, its state and Start or Stop. Below it
  are the licence and source, and a facts strip: version (with Update,
  provenance on hover), shared models, calls in flight, this session's
  calls and the calls since enrolment. The sections follow: the notice (what the network sees, with the
  full text behind a disclosure), enrolment, shared models and network
  options. Enrolment shows the network's steps as a numbered list and the
  confirmation code large. Network options show the calls taken at once
  (`policy.slots`, new) and switch each request kind, tool calls and vouched
  accounts. A connector manifest can name its mark (`presentation.image`,
  `imageDark`) and a one-line credit. Community Tokens uses its own pixel
  art logo, an unmodified copy under CC BY-NC-ND 4.0; its notice records
  the file's SHA-256, and the release notices include it. Engine pages
  share the header, the "not installed" block, the facts cells and the
  progress bar with Sharing, and look the same as before.

### Removed

- The release no longer carries the unsigned in-toto provenance file
  (`PumasLibrary_<version>_Provenance.jsonl`), and CI no longer generates or
  checks it. A release now has 35 assets: the sixteen downloads, one SPDX
  SBOM per download, the third-party notices, `LICENSE.txt` and the SHA-256
  checksums. The release-artifact check
  (`check-artifacts.mjs … release-assets`) no longer takes a source commit
  and refuses one with a reason; the Draft release workflow still checks
  that the tag names the built commit.

- Torch no longer serves FLUX.2 Klein 9B KV FP8, which 0.8.2 still served. Its
  ComfyUI checkpoint declares no architecture or base pipeline, and Pumas holds
  no per-model code. A stable-diffusion.cpp runtime for FLUX models is
  proposed separately (#235).

- Intel Mac runtime builds are no longer offered (ADR 0014): on macOS, Pumas
  runtimes run on Apple Silicon only. ONNX Runtime no longer lists or installs
  upstream's `osx-x86_64` build or its `osx-universal2` build on an Intel Mac
  (Apple Silicon keeps `osx-universal2` as its fallback for older releases
  without an `osx-arm64` build), and llama.cpp no longer offers its
  `macos-x64` build. On an Intel Mac, listing or installing any managed
  runtime is refused before any download with the reason "Intel Macs are not
  supported: on macOS, Pumas runtimes run on Apple Silicon only" (error code
  -32000, class `unavailable`). Builds on every other platform are unchanged.
  Pumas ships only an Apple Silicon macOS package, so this affects source
  builds only.

### Known limitations

- The declaration-driven Nunchaku SVDQuant path is unit-tested and refuses
  with its reasons live, but has not yet generated an image on a runtime with
  the Nunchaku extra installed.
- stable-diffusion.cpp ships its video generation (LTX-2.5) and
  MiniMax-H3-Image unproven: their recipes and requests are unit-tested, but
  no LTX-2.5 or MiniMax-H3-Image model has been run live, and neither is
  marked qualified. Whether an empty `custom_sigmas` list leaves the sampler's
  own schedule in place is unproven too. The Linux variant is qualified on the
  FLUX.3 Image Klein run in
  [`evidence/sd-cpp-linux-x86_64.json`](launcher-data/plugins/evidence/sd-cpp-linux-x86_64.json).

### Fixed

- The side rail scrolls when the window is too short for every engine. The
  engine icons used to run over the memory bar, and the last ones could not
  be reached. In a narrow window, Library and the other places stay
  reachable too.
- Community Tokens: when the network refuses ct-agent as too old
  (`unsupported_version`, reported by ct-agent 0.1.16 and later), sharing
  stops and shows the network's message. Pumas used to start the same
  ct-agent again and again.
- Run options no longer list trellis.cpp, stable-diffusion.cpp or other
  engines that do not serve a model's task as runnable, and serving refuses
  them with `unsupported_task` and a reason naming the engine's tasks; for
  example, trellis.cpp is no longer offered for a text GGUF
  ([#286](https://github.com/MrScripty/Pumas-Library/issues/286)).

- The headless inference candidate builds again. Its protocol schema, the
  desktop contract exported by `pumas-rpc`, passed 1 MiB, and the release
  scripts held it to the 1 MiB bound for small metadata, so "Review Linux
  inference candidate" failed with "metadata exceeds bounded size". The
  schema is now bounded by the digest the compatibility contract pins: a
  schema file is hashed as it streams and refused before it is held when it
  does not match, and the archive's schema member is held to its declared
  size and digest. Manifests, checksum lists and build records keep the
  1 MiB bound.

- Connector status says why it is reconnecting. `reconnecting` gains
  `reason`: the connector's own (Community Tokens' `disconnected` reason,
  such as "box switched off by the gateway steward"), or why Pumas restarts
  it after an exit. A refused box token is told apart: `reconnecting` and
  `failed` gain `token_refused`, with a reason that tells the owner to
  remove the enrolment and enrol again. The connector manifest's
  `reconnecting` mapping may name `reason` and `tokenRefused`, and
  `results.tokenRefused` lists the terminal codes that mean a refused token;
  the Community Tokens manifest maps them. The Sharing view shows the
  reason.
- Ollama runtime profiles launch the server from the version root, where the
  installer places it, instead of a `bin/ollama` path the installer no longer
  writes.

- Connector listener: a call for a model the owner picked to share that no
  profile serves now is refused 503 `model_unavailable`, with its reason,
  instead of 404 `model_not_shared`. Until the connector's next rescan
  withdraws the model (up to 30 s for Community Tokens), the network is told
  the model is shared here but unavailable for now. 404 `model_not_shared`
  stays for models the owner never picked.

- Repeating a Hugging Face search with no kind filter no longer adds another
  copy of its saved result to `search.sqlite`; existing copies are reduced to
  the newest when the cache opens.
- A llama.cpp router profile serves each model with the context it asks
  for while other models stay loaded. Pumas refused an explicit
  `context_size` for a second model whenever any model was loaded ("Unload
  all llama.cpp router models before changing model context size"), so the
  second model took llama.cpp's default context, which `--fit` sizes to the
  free memory. Each model's context is its own preset entry, and llama.cpp's
  preset reload unloads only a running model whose entry changed, so the
  only refusal left is for the same model already running at another
  context. It names that context and says to unload the model first. On an
  RTX 5090 with llama.cpp b12099, LFM3-1.7B and Qwen3-VL-2B at context 8192
  each now use 5.3 GB of VRAM between them (measured 2026-12-22 with
  `nvidia-smi` per process). Before, Qwen3-VL-2B was refused at 8192 and
  loaded with a 153,600-token context in 19.8 GB, 21.3 GB in all.
- Find models' **Cached details (offline)** now lists every repository Pumas
  has seen, not only anonymous file-lookup details. It also reads the search
  cache's repository rows in `search.sqlite`, and details fetched while signed
  in to Hugging Face are kept in their own record next to the anonymous one.
  Gated and private records stay listed after sign-out. Each row shows how it
  was seen (anonymously, with your Hugging Face token, or not recorded) and
  the access it reported. On an install with 1,710 cached repositories and no
  anonymous details, the view went from 0 results to all of them.
- The Hugging Face caches record how each record was seen. `search.sqlite`
  gains a nullable `seen_with` column (`anonymous` or `token`) on its search
  and repository tables, repository tree files gain a `seen_with` field, and
  token-seen detail records carry `"seen_with": "token"`. Older rows stay
  untagged, and anonymous detail records keep their existing format.

- Connector usage survives a killed Pumas. A sharing session's usage was
  saved only when the connector exited, so a Pumas killed mid-session lost
  that session's calls and tokens. The running launch's counts are now
  saved to the connector's settings as each call ends, and the exit adds
  only what was not saved yet; `totals` (which include the running
  session) count each call once.

- An ending runtime install is never missing from `list_runtime_installs`:
  the attempt's end (its settled progress and any failure) is recorded before
  it stops being reported as installing. Refusals of a second install name
  the runtime as its plugin manifest does (`llama.cpp`, not `llama-cpp`)
  (#282).

- Runtime version tags that Windows would not create as named are refused on
  every platform, before any download, with the existing `tag` reason and a
  clause naming the problem: reserved device names in any case and with any
  extension (`CON`, `nul.txt`, `COM1`, `lpt9.zip`), names ending in a dot or
  space (`v1.0.`, `v1.0 `), and `:` stream syntax (`a:b`). The check guards
  every operation on a version's directory, not only installs. Current
  release tags of the shipped runtimes still install (#270).

- Sharing no longer starts by itself when Pumas starts. The connector's
  settings kept the sharing switch, so a Pumas restarted while sharing
  launched the connector again on its own. Sharing is now a choice for
  the session: after a restart it is off (`sharing_off`) until the owner
  turns it on, and the picked models, endpoints, enrolment and accepted
  notice are kept. A settings file an older Pumas saved with sharing on
  still loads, with sharing off.

- A llama.cpp CPU profile now launches with `--device none` as well as
  `--n-gpu-layers 0`, so a Vulkan, Metal, SYCL or OpenCL build no longer
  offloads work a CPU profile asked to keep on the CPU.

- The HTTP server logs why it refused to start (event
  `http_startup_refused`, with the reason: a stop requested during startup,
  the listener exiting early, or a failed custody handoff or publication) as
  soon as it decides, before it drains. Before, the reason was reported only
  after the drain had finished, so a stalled drain left no record of it. The
  test `latched_stop_before_publication_settles_constructor_without_deadlock`
  no longer fails under parallel load: its 5-second deadlock bound now applies
  only to that drain (under 0.1 s even beside the full test suite), not to
  building the server's TLS clients, which took over 7 s on a busy host
  (#275).
- Connector status (ADR 0017 section 5): a stop's result stays shown as
  `stopped` with whether it was complete (an incomplete drain is never shown
  as a clean stop) until the next start or policy change, instead of turning
  into `off` at once. `in_flight` follows each shared call entering and
  leaving the listener. An event type the manifest does not map (such as
  ct-agent's `models_changed`) is counted in the new `unknown_events`, not
  shown as the last error. `engine.engine` is the object the connector
  reported, not that object as a JSON string. Each served model in the
  policy gains `shared_as`, the name the network sees it by.

- Ollama on Apple Silicon now selects upstream's macOS server archive
  (`ollama-darwin.tgz`, or an arch-specific `ollama-darwin-arm64` archive
  when published). Before, the rule spelled macOS `macos` and never matched.
  A release with no matching archive is listed and refused with the reason,
  naming what it looked for and what the release publishes.
- **Set up** on a run panel engine that has no preset yet (for example a
  newly installed Strata) now opens that engine's page with a new preset in
  the editor, scrolled into view, using the defaults the engine declares.
  Saving it returns to the run panel on that engine with the new preset
  chosen; **Cancel** returns to the run panel unchanged. Before, the button
  only closed the panel, and when the panel was opened from that engine's
  page nothing else changed. **Install** on a missing engine opens its
  version list.
- Debug builds of the backend no longer run within about 50 KB of a stack
  overflow while serving a model. Unoptimized code reserves stack for every
  handler future that a request dispatcher could build, so the two RPC
  dispatchers held 1.48 MB of each 2 MiB worker stack under every request,
  and the IPC dispatcher held 1 MB under every IPC call. Each dispatcher now
  boxes the handler it calls, so its frame is 4 to 164 KB. A Torch serve in a
  debug build needed about 1995 KiB of stack and now needs about 780 KiB.
  Release builds are unaffected apart from one allocation per request.
- The model gateway no longer drops a loaded model for a moment every 30
  seconds. A managed llama.cpp router sends nothing on its model event stream
  while no model changes state, and Pumas took that silence for a lost router:
  `/v1/models` and requests for the router's models were refused with 503
  until it reconnected, so agents such as OpenCode failed mid-task. Pumas now
  asks a quiet router whether it still answers and drops it only when it has
  not answered for about 30 seconds, when it refuses or answers with an
  unusable model list, or when its process or listener is gone. While a
  runtime is busy generating, an unanswered status probe (Basalt `/health`,
  llama.cpp model properties, Torch slots, trellis.cpp `/health`) keeps that
  runtime session's last answer instead of removing the model's capabilities.
  Refusals while a router reconnects now carry `Retry-After`.
- `GET /v1/models` keeps listing the models a request can reach when one
  runtime is lost. Before, a single llama.cpp router whose observation was
  reconnecting (or whose model state was uncertain) made the whole list
  answer 503, hiding every healthy model. `data` still holds only routable
  models; a loaded model that cannot be routed now is listed in the new
  additive `unavailable` array with its `profiles`, `code` and a `reason`
  (its router is reconnecting, its state needs a restart, or its Torch
  runtime is not ready; before, a Torch model whose runtime was not ready was
  dropped without a reason). The list still answers 503 with `Retry-After`
  when nothing can be routed while a router reconnects. A request for such a
  model is refused with the same reason. For a llama.cpp router the refusal
  carries `Retry-After` only while its observation reconnects: an uncertain
  router state needs a restart, so it no longer asks the client to retry. A
  Torch model still loading is refused with "still loading; retry when it is
  ready" instead of "serve the model again", without `Retry-After`, since
  Pumas has no estimate of how long a load takes.
- A llama.cpp router that answers a catalog reload late, because it is busy,
  no longer makes its model state "uncertain" until a restart. When Pumas adds
  a library model to the router's catalog and the reload goes unanswered, the
  catalog reads `pending` and the loaded models stay routable; the reload is
  settled by the router's next model list (current once it shows the new
  catalog) and is never sent twice. Only a reload the router does not apply
  within about 30 seconds, or answers with an unusable list, still leaves the
  state uncertain.
- A Torch status reply whose body breaks off in transport now counts as no
  answer, as for the other runtimes, so the session's last answer stands in
  for it instead of the model being refused.
- Download speed shows again while a model downloads. A Library row with a
  known total reads "42% · 18.3 MB/s" (its progress bar says the same to
  assistive technology); paused, failed and queued rows keep their wording
  with no speed. The title bar names a single download as its Library row
  does, with its percentage and speed ("Downloading FLUX.3 · 42% · 18.3
  MB/s"), and counts several with their summed speed. The figures sit beside
  the title bar's status, outside its live region, so a screen reader is not
  interrupted every second. The speed is the backend's, measured over a
  moving five-second window of bytes received now: a resumed, retried or
  restored download no longer reports its retained bytes as received (it read
  hundreds of MB/s for a 20 MB/s source after a resume), files already on
  disk do not count, and a download reports none while it verifies a file it
  received, waits to retry, is pausing or has completed. Before the first
  second of bytes, and again for a second after such a pause, no speed is
  shown.
- Resuming a paused download no longer fails with "A download or another
  operation is using this model library" while a library scan, companion file
  backfill or metadata change is running. Pausing a download starts a library
  scan, so a Resume clicked soon after a pause usually met one. Resume now
  waits for that work to finish (up to 20 seconds in all), and a library scan
  or companion file backfill gives way to it between changes (a backfill
  that then cannot place a model's files while the resumed download runs
  reports that model as busy, for a later run). The download continues from
  the bytes it already has, under the same acquisition. When the library is
  still busy after that wait, the refusal names the work using the library
  ("Could not resume FLUX.3: a library scan is still using the model
  library. Try again when it finishes.") or says that another Pumas process
  holds it. A resume sent while the pause is still settling now waits for
  the pause. When there is nothing to resume, the answer says why ("still
  pausing", "already downloading", "already finished", "was cancelled")
  instead of "Download not found", and carries a `reason_code`. A
  Library-row resume refused by a busy library says the library is busy.
  Errors from backend calls in the desktop app now show only the backend's
  reason, without Electron's "Error invoking remote method 'api:call':
  Error:" prefix. For Rust consumers: `PumasError` gains the
  `LibraryRootHeld` variant (RPC code -32011, as `DownloadRootBusy`), and a
  refused Library-row resume (`resume_partial_download`) no longer reports a
  `download_id` or `status`, as the RPC contract already required.
- A partial download pinned to an upstream commit can be resumed from the
  Library after its tracked download is gone (for example, after it was
  cancelled). Before, such a row was stuck on "Resume is unavailable until
  current recovery information is available." with nothing to do. Resume
  restarts the download in the model's folder from its recorded repository,
  commit and files, as it already did for downloads from `main`; it never
  switches to a newer upstream version. A resumed download keeps the artifact
  identity (such as its quantization) that its folder recorded, for `main`
  downloads too, instead of being renamed to a file group, and keeps the
  recorded model card, release date, download URL, task tag and Hugging Face
  evidence and license of the same repository and version.
- A partial download that cannot be resumed says why, with a reason code and a
  message from the library: no recorded repository or files, an unknown source
  version, files its source no longer publishes at that version, files moved
  to another library drive, another download tracked for or using the same
  folder, a repository or version the source does not find, an unconfirmed or
  unreadable library folder, a missing, linked or moved model folder, linked
  files, or a folder Pumas cannot read. When the folder is a plain folder in
  the library and the download cannot be resumed as it is, the row keeps its
  remove action in view (files moved to another library drive included, since
  an unfinished download cannot be moved back); otherwise it says what to fix
  and offers **Check again**, which reassesses the download. `get_models`
  reports this additively as `artifact.recoveryUnavailable` (`reasonCode`,
  `message`, `actions`: `remove` or `retry`) on partial rows that have no
  `artifact.recovery`, and a refused `resume_partial_download` now returns the
  same message as its `error`, with the same reason as `recovery_unavailable`.
  The Library then lists the models again, and a reason found only when
  resuming stays on the row (in place of its Resume) until its ticket changes
  or the user checks again. `reason_code: recovery_context_stale` now means
  only that the ticket itself is out of date; refusals it used to cover (files
  no longer published, another tracked download, a busy folder) answer
  `recovery_unavailable` with their reason. Recovery tickets issued before
  this release read as stale once; the next library refresh issues current
  ones.
- The run panel's context length reads correctly for long-context models and
  can be typed. Token counts use M for mebi-token multiples, so a model trained
  on 1,048,576 tokens shows "1M" instead of "1024K". The step's heading and
  the slider's spoken value give the exact count, such as
  "1M tokens (1,048,576)" or "100,000 tokens"; the engine page shows a served
  context as "1M" or "100,000", and a scale label is never an approximation
  (a 1,000,000-token model's top stop reads "1,000,000"). A
  token field beside the slider takes an exact count, moves the slider to the
  nearest stop and runs with the typed count; it replaces the "Exact context"
  field under More settings. A value that is not a whole positive count is
  refused with the reason, and a count past the model's trained context gets a
  warning saying so rather than a clamp. The slider still ends at the model's
  own trained context and labels a readable subset of its stops. Editing the
  context right after a preset was chosen could be lost when the panel
  initialised its settings; that no longer happens.
- A native runtime installed before volume identities were reboot-stable
  (an older llama.cpp build, for example) no longer reappears as an
  installation at every startup. Its custody record names the versions
  folder by a device number, which a reboot can give to another drive, so
  startup recovery found the folder "changed" and kept reporting a staging
  cleanup that could never run. Whenever a recorded root no longer matches
  (for this reason or because the root really moved) and nothing is staged
  under the current root, recovery now settles: the version reads as
  installed, and the reason is logged once per startup instead of being
  published as installation progress. Staging that is present is still kept
  for reconciliation and reported. When the version's own install-attempt
  record binds a root that no longer matches, removing or reinstalling it is
  still refused, now with a reason that says so.
- The installation progress file (`launcher-data/cache/installation-state.json`)
  is replaced whole through a temporary file and a rename, and every
  tracker that shares it writes in the order its snapshots were taken, so an
  older snapshot never replaces a newer one. Its writes used to run detached
  and could overlap, so a shorter record could land over a longer one and
  leave a torn file. A torn or unreadable file, and temporary files left
  behind by a process that stopped mid-write (untouched for a minute), are
  removed at startup with a warning. A failed write is logged and never fails
  the install step that changed the progress. Download progress that is still
  in flight reaches the file at most once a second.
- The model library's columns line up across rows and groups at every window
  width: every row shares one column template, a row's modalities cell no
  longer shifts the cells after it when that column is hidden, and cells that
  truncate show their full text on hover.

- The version manager lists every stable llama.cpp release. llama.cpp now
  publishes stable `vX.Y.Z` releases beside its daily `bNNNNN` builds; a
  stable release carries no binaries of its own, only the name of the build
  it was made from. Pumas read one page of releases, which the daily builds
  fill, so it listed at most one or two stable versions. It now finds the
  stable releases from the repository's `v*` tags and pairs each with the
  build of the commit its tag points at; a stable release that cannot be
  fetched or paired is listed with the reason. What each tag led to is kept
  between refreshes, so after the first a refresh costs two GitHub API calls
  and a few rechecks, which come due spread over a day or two. A rate-limit
  refusal stops the lookups and keeps what was found; with nothing cached,
  what was found is listed with the reason instead of nothing. Release
  listings now record a schema version per repository, so a llama.cpp
  listing written before this change is refreshed at once and installs as
  before while it is served. The lookups stop short of the GitHub API
  requests the other runtimes' listings need before the limit resets (a
  recheck they cannot make lists what was found before), and a
  build pointer that cannot be paired is remembered with its reason until
  its recheck. After an install or removal the version manager reads its
  listing again from the cache, so the new-version indicator follows the
  installed versions. Which releases the version manager offers
  (the newest patch of each minor version, and pre-releases only when asked
  for), which is the latest stable release, and whether it is newer than the
  installed versions are now decided by the backend and reported in each
  listed release's new `offer` (`offered`, `prerelease` or `superseded`),
  `latestStable` and `newerThanInstalled` fields; the install dialog gains a
  "Show pre-releases" option, so a daily build can still be installed.
  Installed versions are always listed.
- Closing the library on Windows could hang another thread forever. When the
  model-library watcher stopped, it closed its directory handle before the
  last change notification was handled. That notification then re-armed a
  directory watch on the closed handle number, which Windows may already have
  given to another thread's open directory. The re-armed watch blocked that
  directory until something changed in it, so listing or closing it on the
  other thread never returned. The watcher's file-notification library is
  now notify 9. It waits for the pending notification before closing the
  handle. This was the S3 acquisition test hang on Windows (#274).
- llama.cpp CUDA builds bring their own CUDA libraries. Upstream's archives
  link the CUDA runtime and cuBLAS but ship neither, so a Linux CUDA build
  loaded whatever CUDA toolkit the host had installed, and on a host without
  one its CUDA backend silently failed to load and llama.cpp ran on the CPU.
  On Linux, installing a CUDA build now also installs the newest CUDA runtime
  and cuBLAS wheels NVIDIA publishes for the build's CUDA major version (at
  least the toolkit the build was compiled with, read from its asset name),
  and the NVIDIA wheels they require, into `cuda/lib` of the version with a
  record of what was installed. Every CUDA toolkit library (`libcu*`,
  `libnv*`, `libnccl*`, apart from the driver's own) that a file of the build
  or of those libraries links is checked to be there, and an install that
  would miss one is refused with its name; a damaged library is refused by
  name too. The server's library path starts with its own directory and those
  libraries, then the path Pumas inherited, which some hosts need to reach the
  driver. On Windows, the CUDA build installs with the
  `cudart-llama-bin-win-cuda-*` archive upstream publishes beside it, whose
  DLLs go next to the server, and the import tables of every DLL and
  executable there are checked the same way, so no CUDA DLL resolves from the
  host's `PATH`.
- A Linux llama.cpp CUDA build installed by an earlier Pumas can be repaired
  in place. The engine's versions show each version that needs a repair, why,
  and a Repair button with its download size; it downloads NVIDIA's CUDA
  runtime and cuBLAS into the version with the same verification, record and
  check as a fresh install, and shows its progress. Until it is repaired,
  launching it is refused with a reason that names the repair; Pumas never
  downloads at launch. The JSON-RPC methods `get_version_repair` and
  `repair_version` (additive) do the same for other clients.
- llama.cpp's versioned releases (`v1.1.1`) are listed and install. Upstream
  publishes them without binaries, made from the same commit as one build
  release (`b12977`). Pumas used to drop them from the version list because
  they had no archive. Each is now listed in every build its commit's build
  release publishes (`v1.1.1+cuda-12`), and installs that release's archives.
  When that build release is older than the listed pages, it is fetched by the
  tag the versioned release's `nightly-tag.txt` names. A versioned release
  whose build release cannot be found is listed with the reason it cannot
  install, and so is one made from a branch or with no build for this
  platform. The version manager offers the newest patch of each build
  (`+cuda-12`, `+cpu`) separately, compares versions without the build part,
  and never lets a release that cannot install hide an older one that can or
  become the "new version". Build releases are listed as before.
- The launcher update notice now appears when a newer release exists. The
  desktop checked a `success` field the update-check reply never had, so the
  notice never showed.
- The desktop decodes every backend reply it uses, and the request it sends,
  with the declaration exported from the Rust type, and refuses a reply that
  does not match with a reason instead of passing it on. Bridge methods the
  desktop no longer calls were removed from the renderer; the backend RPC
  methods remain.
- A managed runtime that exits or crashes by itself now shows as stopped after
  an error straight away. Its session pushes the terminal state (and its
  start) as a runtime-profile `status_changed` event, so the desktop updates
  from the backend instead of only noticing when status is next read.
- Releasing a library's store lease (on Linux and macOS) frees it at once. A
  child process started at the same moment by another thread kept the lock
  until its exec, so the next owner, or the confirmation step of
  `--release-stale-instance`, could be refused as if a Pumas process still
  held the library.
- Desktop startup with a slow or hung backend now ends on "Library could not
  start" with the reason ("The library backend did not finish starting within
  30 seconds") instead of the reasonless "Desktop bridge unavailable" screen,
  or a guess that another app was using the library. The window's
  presentation watchdog now waits out the backend's readiness deadline, and
  that deadline also bounds the startup health check.
- The desktop window sometimes stayed hidden at startup until its watchdog
  fired and then showed "Desktop bridge unavailable" (or, rarely, quit with a
  startup error): a repaint request during the first-frame check could
  produce no frame. While it waits, the check now repeats the request with a
  copy of the page's current surface.
- Quitting while the backend is still starting, or after it never became
  ready, no longer sends a shutdown request to `127.0.0.1:80`; the desktop
  closes the backend's stdin, its own shutdown signal. On Windows the quit
  used to wait 30 seconds and then force-kill the backend.
- A model download shows how far it has come. Its total was unknown
  whenever one selected file was stored as a plain Git file (a README,
  license, config or index beside the weights), so explicit-filename and
  GGUF quant downloads read 0% while gigabytes arrived. The total now counts
  the size the pinned repository publishes for every selected file, and it
  is known before the transfer starts. A download admitted without a total
  (by an earlier release) gets it when it resumes or restarts. How each
  file is verified is unchanged.
- Without a known total, the download reports no percentage
  (`progress: null`) instead of 0%. The library row and the header show the
  bytes downloaded and the speed instead ("3.83 GB downloaded ·
  183.0 KB/s"), and the search row's ring waits instead of sitting empty,
  with the bytes and speed on its button.
- Version lists from GitHub (Torch, llama.cpp, Ollama, trellis.cpp, Basalt,
  the ONNX Runtime fallback, and the launcher's update check) no longer fail
  on a slow connection. A request used to be abandoned after 15 seconds
  however much of it had arrived, so the 3 MB Torch list showed "No versions
  available". Now a request gives up only when GitHub stops sending for 30
  seconds (or a connection takes 15 seconds), and a page that stalls is
  requested again, as is a release's asset metadata. Pages are fetched
  gzip-compressed, about a third of their size. When a refresh fails, the
  saved list stays on screen with the reason, which names its cause (such as
  a connection closed partway through, or damaged gzip);
  `get_available_versions` reports it in `refresh_failure` (with `cached_at`,
  and `rate_limited` and `retry_after_secs` when GitHub's rate limit refused
  it, so the rate-limit notice shows) and `get_github_cache_status` in
  `refresh_error`. After a failed background refresh, listings show the
  saved list without asking GitHub again until the cache's hour is up or the
  user refreshes. A listing served while its expired cache is refreshed says
  so in `refresh_pending`, and the desktop reloads it when that refresh ends,
  instead of showing an earlier refresh's failure. With no saved list, the
  page says why the list could not be fetched instead of suggesting filters.
  The Torch list's two-minute limit is gone, and the desktop waits as long as
  GitHub keeps sending. A rate limit's reason reads "retry after 60 seconds"
  rather than "retry after Some(60) seconds".
- A diffusers package is classified from its own `model_index.json`: what
  its pipeline and component classes generate (video, images or audio)
  outranks its repository's task tag. LTX-2.3 packages tagged `text-to-audio`
  were filed under `audio/` and served as speech; Wan packages imported from a
  folder were recorded as text-to-image. Downloads read the repository's
  `model_index.json` before choosing where to put the files, and imports file
  the package under the category its record states. Image-conditioned
  pipelines record `image-to-video` or `image-to-image`.
- A package that ships its weights both in a safe format and as a pickle
  (for example `model.safetensors` beside a slightly larger
  `pytorch_model.bin` in a full Transformers repository) is recorded with the
  safe file as its primary, so engines no longer refuse it. Imports,
  downloads and S3 finalization pick the primary file the same way: a safe
  format (safetensors, GGUF, ONNX, Basalt) before a pickle-based one, then
  the largest.
- A copied import that names its Hugging Face repository (`import_model`
  or `import_models_batch` with `repo_id`, over the API or IPC) is
  classified and recorded as a download of that repository: Pumas reads the
  repository's task tag and evidence (once per repository in a batch) and
  classifies the files with them, so placement, category, `pipeline_tag`,
  task and modalities agree with the download. `ilintar/trellis2-gguf` was
  recorded as an `llm` with an unknown task; it is now an image-to-3D
  `diffusion` model. The repository's card, license, date and URL are
  recorded too, a copied diffusers folder included. An in-place import that
  names its repository without its declarations takes them from the Hub the
  same way, over the API and IPC. A copied folder is classified by the same
  rules as a staged download, after it has been vetted (links and anything
  but regular files are refused before any of it is read). When the Hub
  cannot be read, the import is classified from its files, stays marked for
  the online lookup, and records the reason as the review reason
  `source-declarations-unavailable: …` in the import's own write (copied
  and in-place alike).
- `refetch_model_metadata_from_hf` records the repository's task tag and
  evidence and re-detects the model from its files with them, in one write,
  so the task follows (it left `image-to-3d` models with an unknown task).
  A refetch is not a confirmation: a person's chosen category is kept, and
  when only weak evidence (a fallback or a lone task tag) gives another
  category, the record keeps its category and asks for a person's choice
  with a `needs-confirmation: …` review reason (`set_model_category`). Only
  strong evidence changes the category; a person's choice or strong
  evidence drops the request. Before, the listing's kind alone set it.
- A full-repository download includes weights the repository commits as
  plain Git files instead of LFS (a small model's `model.safetensors`, for
  example). They were left out, so such a package was recorded with its
  pickle or another format as the primary. They are verified against the
  size the pinned commit publishes, whether the whole repository, a list
  of files or a single file is selected, and when a download is recovered,
  and, before they are put in place, against the Git blob id the pinned
  commit publishes for them (their content hash); a file of the right size
  with other bytes is refused with that reason and not imported.
- A file whose transferred bytes do not match the digest its source
  publishes (an LFS SHA-256 or a Git blob id) is refused with a reason that
  names the file. Its bytes are discarded instead of kept as a partial
  file, and nothing is recorded for it, so resuming the download fetches it
  again. Before, the kept bytes failed the same check on every resume and
  the download could only be cancelled. (Where a final file of an older
  download is being matched against a new transfer, the mismatched part is
  kept and the next attempt fetches the file afresh.)
- A download of a repository with a weight stored outside LFS that was in
  progress under an earlier release does not resume after the upgrade: the
  weight is now selected with its size and Git blob id, so the resume is
  refused with "Exact acquisition demand changed selection or workspace"
  and nothing is lost. Cancel it and start the download again.
- A bare VAE checkpoint (FLUX.2's `flux2-vae.safetensors`, for example) is
  recognised as image generation. Its `encoder.conv_in`/`conv_out` tensors
  matched the speech-encoder pattern and made it audio. Speech encoders'
  convolution stems (`encoder.conv1`, `encoder.conv.conv_layers.N`) still
  count as audio.
- The library consistency repair acts only on strong evidence: a category
  resting on a fallback (format signature, names, folder) or a lone task
  tag is reported with `needs_confirmation: true` and the code
  `needs_confirmation` (`blocked_code` on a finding, `reason_code` on a
  repair; every refusal carries a code beside its reason), and neither
  restated nor moved to another category until a person chooses it. A
  move within the category bucket to the recorded family goes ahead.
- A model placed from a staged download (an S3 prefix, for example) is filed
  under the category its record states: without a hint, a GGUF went to
  `unknown/` while its record said `llm`.
- Moving a model to a new family no longer leaves its old family directory
  behind empty, keeps the index rows that name it (metadata overlays and
  history, dependency bindings, link exclusions) instead of dropping them, and
  updates the runtime routes and completed downloads that name it. A
  completed download now names the model it published (`libraryModelId`)
  instead of `null`.
- Confirming a candidate source with `reidentify_imported_models` (a written,
  non-dry run) no longer overflows the RPC thread's stack and stops the
  backend in debug builds.
- On Windows the Torch sidecar could refuse a library model with "model_path
  must be inside an approved model root" when it received the model's path in
  Windows' canonical `\\?\C:\…` form. It now compares model paths and roots
  in their ordinary form, so the drive-letter prefix no longer matters.
- On Windows, importing a model folder with subfolders (a Diffusers package,
  for example) as a download of its source failed with "Access is denied".
  The staged copy still held its subfolders open when it was moved into the
  library, which Windows refuses. Those handles are now closed first, and an
  I/O failure while staging names the operation and the path.
- Importing a model folder by copying it keeps every file name and subfolder
  exactly. Before, only Diffusers folders did; other folders had names
  rewritten and subfolders flattened, so a sharded Transformers package's
  `model.safetensors.index.json` became `model_safetensors_index.json` and
  the model lost its weights. A single imported file is still renamed as
  before.
- Registering a folder outside the library in place is refused with a clear
  reason and what to do instead (copy it in with `import_model`, import it as
  a download of its source, or register a Diffusers folder where it is),
  instead of "download recovery path is outside its verified filesystem
  authority". In-place import still only registers folders already in the
  library.
- Import metadata lookups no longer guess. A GGUF is no longer matched to
  the safetensors repository it was converted from, a name match always
  requires confirmation (a reranker was matched to an unrelated mlx
  repository without it), lookups use the recorded original file name, and
  a refetch without a recorded repository identifies the model by its bytes
  instead of deriving an owner from the model ID's family segment. The
  import wizard no longer turns embedded GGUF metadata into a match itself,
  and never forwards a match that needs confirmation.
- Finished downloads no longer stay marked `pending_online_lookup`.
- Diffusers packages, sharded safetensors sets and model directories import
  through the download of their source too. Shards match by SHA-256; configs,
  tokenizers and shard indexes match by size and Git blob id, and matching
  local copies are reused instead of fetched. Only what the local copy lacks
  is fetched, with consent. A partial match is reported and needs
  confirmation.
- Pumas looks up the source of every imported model without one once, in the
  background, and applies it only when the bytes confirm it. Ambiguous or
  name-only matches are recorded for the user to confirm; models with no
  match are marked `lookup_not_found` with when and why and are not retried
  automatically. Offline or rate-limited lookups are retried later.
  `get_source_lookup_status` shows the progress, and
  `reidentify_imported_models` can retry a model or confirm one of several
  identical repositories (`claims`).
- Torch transcription no longer needs a model-specific loader, so a Cohere
  ASR model in a runtime that lacks librosa is refused at load with that
  reason (reinstall the runtime to add the audio packages) instead of failing
  without one.
- When a Torch runtime cannot serve a text embedder or reranker because
  Transformers does not import, the reason now says to install that Torch
  version again or select another one. It used to ask for "an adapter that
  includes Transformers", but Torch installs no longer have adapters. A
  runtime refused for another reason, such as a protocol mismatch, now
  reports that reason instead.
- A Torch embedder or reranker whose weights need a quantization package the
  install lacks, such as the NVFP4 `compressed-tensors` packages, is now
  refused with the method and format it declares. It used to fail with
  "Torch runtime failed to load model; inspect its log".
- An ONNX embedder whose output holds NaN or infinity now fails with that
  reason, naming the input and suggesting the CPU or another precision. Such
  output comes, for example, from harrier-oss-v1-270m's fp16 graph on CUDA.
  It used to surface as "The ONNX provider could not complete the request".
- Large S3 files no longer fail when one download takes longer than about 30
  seconds per attempt; each ranged request now has its own budget.
- A refused S3 selection, such as a missing bucket, no longer blocks the next
  S3 import until the app restarts.
- Third-party notices are generated during each release build from the locked
  dependency inputs, embedded in every package and archive, and attached to the
  GitHub release as `PumasLibrary_<version>_ThirdPartyNotices.txt`, as before.
  The repository no longer carries the generated notices and inventories
  (`docs/release-attribution/`, about 200,000 lines per release). CI now fails
  when a shipped dependency has no license text or declares a license outside
  `rust/deny.toml`. Provenance records the SHA-256 of the attached notices.
- The notices now cover only what Pumas ships: the bundled Rust crates,
  JavaScript and Electron. They no longer reproduce the licenses of runtimes
  Pumas downloads from upstream on request (managed CPython and uv, ONNX
  Runtime), which Pumas does not redistribute. The Torch acceptance run no
  longer downloads the CPython full archive to collect its licenses.
- On Windows the Torch sidecar refused every library model ("model_path must
  be inside an approved model root"): Pumas gave it the library root in its
  canonical `\\?\C:\…` form, which never contains the ordinary `C:\…` model
  path. The roots now reach the sidecar in their ordinary form.
- Linux CUDA installs of Torch 2.14.0 `cu130` failed with "Untrusted or
  non-binary artifact for torchvision": pip preferred PyPI's newer
  torchvision over the official index's build for that CUDA version. The
  resolver now passes over such versions until torchvision comes from the
  official index, and leaves image support out with its reason if the index
  has none.
- Downloading a sentence-transformers model (for example all-MiniLM-L6-v2
  with its module files) no longer ends in "Required pinned package-facts
  output is stale or unsupported" while the model is actually complete. Pumas
  recorded the model's declarations while the download was still settling;
  it now waits for the download to finish first.
- A managed Torch profile set to the GPU loads models on Metal (MPS) on
  macOS instead of asking the sidecar for CUDA, which Apple silicon lacks.
- The Torch launch configuration names the venv's Python at its native place
  (`venv\Scripts\python.exe` on Windows) instead of `venv/bin/python`, so the
  persistent sidecar owner no longer has to correct it per platform.
- A Torch runtime whose Torch no longer imports as its installed version (a
  damaged install) now says so when it refuses to start or serve, and names
  the repair: remove the version and install it again. A damaged Torch
  version can now be removed even while it is the selected one (a healthy
  selected version still cannot). Afterwards your default version is
  selected if one is installed, otherwise none is, and a reinstall of the
  removed version must be selected again.
- A companion backfill dry run now reports the metadata changes the real run
  makes, per model, in a new `metadata_changes` list (field, `before`,
  `after`, and kind `fill`, `change` or `remove`). Before, it listed only the
  files to fetch, so a `requires_custom_code` flip from a stored
  `config.json` `auto_map`, the card and license records, and keys dropped
  when `metadata.json` is rewritten were invisible until the real run. The
  dry run and the real run compute the record with the same code, and the
  real run reports the changes it applied in the same list. To know the
  card and license digests and a planned `config.json`'s `auto_map`, the dry
  run now reads those few planned files into memory, verified against the
  Hub's published hashes; it still stores and writes nothing.
- Companion backfill errors now carry their real reason instead of always
  `hub_unavailable`. New reasons: `repository_moved`, `repository_not_found`,
  `unauthorized` (gated, private or a rejected token) and `local_failure`;
  `revision_unavailable` now means the revision itself is missing, and
  `hub_unavailable` is kept for network failures, rate limits and server
  errors. A renamed repository (for example `Comfy-Org/flux2-dev` to
  `Comfy-Org/Flux-2-Dev`) is reported in a new `moved_to` field. The backfill
  follows it only when the model's pinned commit, or its weight digests,
  are confirmed in the new repository. It then records the move: `repo_id`
  (and a download URL or publisher that named the old repository) names the
  new repository and the old ID is kept in `repo_id_aliases`, also when no
  companion file is missing.
- A companion backfill no longer skips models as `model_busy` because a
  short library change, such as a reconcile, held the library at the
  moment of placement. Placement now waits for the library within the
  backfill's configured transfer retry policy
  (`PUMAS_HF_DOWNLOAD_MAX_RETRIES`, `PUMAS_HF_DOWNLOAD_MAX_RETRY_ELAPSED_SECS`)
  and wakes as soon as a holder in this process releases it. The wait is
  reported per model in `root_wait_ms`. The backfill also announces its own
  placement to the file watcher, as it indexes the model itself; before,
  that placement triggered a reconcile that held the library while the next
  model, whose verified files were already staged, tried to place them.
- A library backfill now removes the staged transfers left by earlier runs
  that no current plan can resume or reuse, for example after a model's
  revision or missing files changed. Stages a current plan can still use
  are kept. The report counts them in `stale_stages_removed` and lists
  any that could not be removed in `stale_stage_errors`.
- A copied import, and the metadata written while a download's auxiliary
  files are stored, now set `requires_custom_code` and `custom_code_sources`
  from the stored `config.json` `auto_map` instead of recording `false`.
- The Torch engine's description no longer says it has an
  "OpenAI-compatible API". The sidecar's own `/v1` routes are a private,
  OpenAI-shaped text subset; clients use the Pumas `/v1` gateway.
- The sentence-transformers declarations reactor no longer resolves a
  model twice when a change to it is read while its first resolution
  finishes. Enqueuing now checks the settled set under the same lock that
  settles and dequeues a model, so the stale "not settled" read taken before
  the record lookup cannot queue it again.
- A download from a source that closes every connection part-way (as
  GitHub's package CDN does on long files) now completes: an attempt that
  extends the verified prefix starts the retry count again, so the budget
  bounds consecutive failed attempts after the last progress.
- A CPU runtime preset also hides Vulkan devices from ggml-based runtimes
  (`GGML_VK_VISIBLE_DEVICES` empty, beside the CUDA and ROCm variables), so a
  ggml Vulkan build (llama.cpp, stable-diffusion.cpp) sees no GPU device.
- The Sharing view's enrolment now says how to get the code it asks for. A
  connector manifest's `network` may name `enrollUrl` (the network's page
  that issues the one-time code, an https URL), `enrollCodeLabel` and
  `enrollSteps`; `get_connectors` projects them as `enroll_url`,
  `enroll_code_label` and `enroll_steps`, and the view shows the label, the
  steps and a "Get your code" link, with the generic wording when a
  manifest gives none. For Community Tokens the field reads "Enrolment
  code", not "Invite code": the invite goes into the network's page, which
  issues the one-time code `ct-agent enroll` takes.

### Security

- The plain-text Hugging Face token of earlier versions
  (`~/.config/pumas/hf_token`) is moved into the OS keychain at startup, in
  the background so that a keychain unlock prompt never holds up the backend:
  stored, read back and verified, then the file is deleted. A run killed part
  way finishes the move at the next start. When the keychain is unavailable
  the file is kept, still used, and reported in the auth status and the
  Hugging Face dialog with the reason; Pumas never writes it again.
- `install_version` refuses a version tag that is not one directory name
  (`../x`, `..`, an absolute path, a `/` or `\` separator, or an empty tag)
  with a `tag` validation error before it looks up the release or writes
  anything. The check runs for every runtime, both when the version manager
  admits the install and in the installer that all runtimes share. Before,
  only removal, dependency and launch checked the tag at that level, and
  each installer relied on its own check.
- `serde_json` is now at least 1.0.157, which fixes RUSTSEC-2026-0649
  (deserializing `RawValue` from a map skipped JSON validation),
  RUSTSEC-2026-0650 (parsing a `Value` from untrusted input could overflow
  the stack) and RUSTSEC-2026-0659 (a `bool` map key could produce a
  non-UTF-8 error message). Pumas parses untrusted JSON from model
  repositories and runtimes, and uses `RawValue`.
- Compatible Rust dependency updates: `roxmltree` 0.21.3 rejects elements
  with more than 65,535 attributes and removes quadratic parsing cases in the
  S3 XML responses Pumas parses; `tokio` 1.54.2 handles panicking wakers
  without corrupting the runtime; `hyper` 1.13.1 cancels a rejected HTTP/1
  upgrade; `http` 1.6.0 rejects non-ASCII header strings. `core-foundation`
  and `windows-core` each resolve to one version. The AWS SDK crates stay at
  their current versions: every newer `aws-smithy-types` needs Rust 1.94.1,
  and the repository builds with Rust 1.92.0.

## [0.8.2] - 2026-12-01

See the [release notes](docs/release-notes-0.8.2.md) for downloads. 0.8.1
was tagged but never released: its build's dependency scan refused `url`
2.5.8 (see Security), so no downloads were produced. 0.8.2 contains
everything listed for it. The raw-device and Windows Torch fixes below were
already in the 0.8.0 downloads, which were built after the 0.8.0 notes were
written; they are listed here for the first time.

### Added

- Pumas reads an optional `PUMAS_GITHUB_TOKEN` and sends it only to the
  GitHub API (`api.github.com`) when listing or resolving runtime releases,
  which lifts the anonymous rate limit. Pumas never stores the token, never
  logs it, and never passes it to runtimes or other child processes. Without
  it, requests stay anonymous as before. CI passes the job's short-lived
  `github.token`, so no credential is committed.

### Changed

- Release assets are named with one scheme again, the `PumasLibrary_` scheme
  of v0.7.0:
  `PumasLibrary_<version>_<Kind>_<OS>_<arch>[_NoInference].<ext>`, where Kind
  is `Headless`, `Setup` or `Portable` and the inference build is the
  unsuffixed default. Release metadata uses the same prefix
  (`_Checksums_SHA256.txt`, `_Provenance.jsonl`, `_ThirdPartyNotices.txt`).
  v0.8.0 mixed four styles (`Pumas.Library-*`, `Pumas.Library.*`,
  `pumas-library-electron_*`, `pumas-rpc-*`), so scripts that download 0.8.0
  assets by name need the new names from 0.8.2 on.

### Fixed

- ONNX Runtime can be installed again. Since 2026-11-17 the
  `microsoft/onnxruntime` GitHub repository answers 404, so the ONNX Runtime
  panel failed with "GitHub API returned 404" and ONNX profiles could not
  launch. Pumas now lists and installs ONNX Runtime from Microsoft's Python
  wheels first (`onnxruntime` on PyPI; `onnxruntime-gpu` on PyPI and on
  Microsoft's `onnxruntime-cuda-12` and `onnxruntime-cuda-13` feeds), and from
  the GitHub releases only when the package indexes cannot list any. Each wheel
  is verified against the SHA-256 its index publishes, and only its native
  libraries (the runtime and its execution providers) and license files are
  kept, in the same layout as before; no Python is needed. A CUDA build
  installs the `onnxruntime-gpu` wheel whose metadata names its CUDA
  libraries. When no source can list releases, the error names each source and
  why it failed. Builds keep their names (`v1.32.0+cpu`), and versions already
  installed from GitHub archives keep working without a reinstall.
- A copied import no longer reaches the file watcher as an external change,
  so a background reclassification cannot race the import's own finalization.
  Payload proof also ignores the brief staging sibling of an atomic
  `metadata.json` replacement; any other unbound entry is still refused.
- A copied import finished before stable volume identities, such as a GGUF
  reranker or audio model, can again be finished with "Verify and finish
  import" after a reboot renumbers its drive. Its receipt recorded a raw
  device number, which now names a different volume, so every file binding
  failed although the files were intact. When every binding in the receipt
  shares one raw device number and its library root is this library's own
  folder, the receipt adopts the library's stable volume; the file bindings
  and the SHA-256 rehash are still checked.
- Torch installs on Windows no longer fail with "Could not install packages
  due to an OSError: [Errno 22] Invalid argument" while pip installs numba.
  Pumas gave pip and uv their temporary directory as a canonical `\\?\`
  path, which Windows does not resolve `..` in, and wheels such as numba
  install their scripts through `lib/python/../../bin`. Child processes now
  get the ordinary form of the same path.
  The installed-wheel check that follows now compares the acquired Torch
  wheel by file identity instead of path text, since pip reports it as a
  `file:` URL and Pumas names it by its canonical path.
  On Windows the staged-package check also accepts a wheel RECORD that
  writes paths with the native `\` separator, as torchvision's Windows wheel
  does, and the second row pip appends for such a file with `/`. Parent and
  absolute paths, and any other duplicate, are still refused.
- On Windows, stopping a runtime recorded by an earlier Pumas no longer
  refuses a process that has already exited. Windows can still list an
  exited process while something holds a handle to it; Pumas now checks the
  process object's exit state before treating it as running.
- A copied model whose folder was moved or edited by hand no longer makes
  Pumas report an incomplete shutdown. The background check the file watcher
  starts still refuses to adopt a publication it cannot verify and logs it;
  that refusal is no longer counted as a failed task.

### Security

- `url` is updated to 2.5.9. Version 2.5.8 overflows the stack in
  `Url::origin()` on nested `blob:` URLs (RUSTSEC-2026-0592,
  GHSA-hrj5-67jp-wqp9), which aborts the process. It reached Pumas through
  `reqwest` and the S3 client.

## [0.8.0] - 2026-11-13

See the [release notes](docs/release-notes-0.8.0.md) for upgrade steps,
downloads and known limitations. This release also includes the fixes from
the 2026-11-02 audit
([PR #91](https://github.com/MrScripty/Pumas-Library/pull/91)).

### Added

- Typed generic model operations and capability discovery, including bounded
  Image-to-Text requests and explicit model/projector roles. Availability still
  depends on the selected model, serving profile and qualified runtime.
- Authenticated local owner discovery, explicit existing-library enumeration,
  owner retention and generation fencing for embedding consumers.
- Digest-bound local imports and conditional S3 single-object/authored-bundle
  acquisition, with immutable selection and retained download custody.
- Pinned inference-enabled headless candidate assembly for Linux x86_64,
  Windows x86_64 and macOS ARM64. The release inventory now requires sixteen
  artifacts; assembly and startup do not qualify pretrained inference.
- `GET /v1/served-models` lists every served model and profile with its
  provider, context size and capabilities, so consumers discover models
  instead of configuring profiles by hand.
- `multimodal_embedding` capability: image and mixed text/image embeddings
  for llama.cpp embedding models with a projector, such as EmbeddingGemma 2.
- `decision` capability: typed choice/score/yes-no questions answered with
  probabilities by llama.cpp native decision models such as Kev, OpenJev and
  Laya.
- `rerank` capability and `POST /v1/rerank` gateway route: llama.cpp
  rerankers score documents against a query, most relevant first, with an
  optional `top_n`.
- Modality primitives (ADR 0005): served models and capability descriptors
  report the input and output modalities their runtime declares
  (`modalities`, `input_modalities`, `output_modalities`). Audio parts (PCM,
  sent to llama.cpp as WAV) are accepted in chat messages, `content_batch`
  items and `decision` input wherever the model declares audio, and refused
  with `unsupported_modality` where it does not. Router profiles serve image
  and audio input as well as dedicated ones. Models without a recorded task
  are described by their runtime's own declaration.
- Models are grouped by what they are used for, with new **Decision and
  evaluation** and **Video generation** categories. Each row shows the inputs
  and outputs the model handles and marks LoRA/PEFT adapters. A "Used as"
  choice in the model's metadata window overrides detection and survives
  re-scans (`set_model_category` RPC).
- `audio_transcription` capability: Cohere ASR transcribes speech through the
  Torch sidecar (`POST /api/audio/transcriptions`, advertised as the
  `audio_transcription` sidecar capability). The `cohere-asr` Torch adapter
  resolves current packages with a Transformers 5.4 floor, and `cohere_asr`
  configs are classified as audio models.
- Hugging Face downloads keep the model card, license and notice files
  (`LICENSE*`, `NOTICE*`, `USE_POLICY*`, `COPYING*`), the repository's code
  and its other metadata files with the selected weights, scoped to the root
  and the folders that hold the selected weights; other weight variants are
  never pulled. Metadata records the stored card and license
  (`model_card_artifact`, `license_artifact`, with SHA-256 and source URL) and
  the code (`custom_code_sources`, `requires_custom_code`). Code is stored for
  inspection only and never executed; Torch refuses an `auto_map` model whose
  architecture Transformers does not implement and names the code it would
  need. Model IDs and directories do not change. Download options report
  `companionSizeBytes`.
- Companion backfill (`backfill_model_companion_files`,
  `backfill_library_companion_files`, dry run by default) fetches the card,
  license, code and metadata files existing models are missing, at their
  recorded commit, through hash-checked, resumable acquisition. Weights and
  identity are untouched; local imports and vanished revisions are skipped
  with a reason. `get_model_documents` returns the stored card, licenses and
  code, shown in the model window's **Card & License** tab.
- Sentence-transformers declarations (pooling, normalization, `LogitScore`
  tokens, prompt template, prompts) are recorded in model metadata as
  `sentence_transformers`, resolved from the model's package or lineage (its
  source repository, then its single base model) at an immutable commit.
  Models are resolved automatically when they become complete (downloads,
  imports and conversions); `resolve_model_declarations`
  (optional `repo_id`) resolves any library model
  ([ADR 0007](docs/adr/0007-model-declarations.md)).
- ONNX Runtime embeds with the pooling (mean, CLS, last token, max) and
  normalization a model declares, accepts graphs that take `position_ids` and
  segment ids, and reranks with cross-encoder graphs (one relevance logit per
  pair) through `rerank` and the gateway's `/v1/rerank`. Graphs needing inputs
  the adapter cannot supply are refused at load with their names, and ONNX
  validation errors now carry their reason.
- Torch serves text embedders and rerankers from local Safetensors packages
  (for example Prism-Qwen3.5-Reranker, bge-reranker-v2-m3, harrier) through
  `text_embedding`, `rerank`, `/v1/embeddings` and `/v1/rerank`, computing what
  the model's recorded declarations say even when the package lacks its
  sentence-transformers files. A runtime advertises them when Transformers
  and Jinja are installed, which every Torch install now includes; the routes
  come from the sidecar shipped with Pumas, so installed runtimes gain them
  without a reinstall.
- Cross-encoder rerankers published as text classifiers (for example
  bge-reranker-v2-m3) are recorded as rerankers: a GGUF ranking head without
  a decision head, or a `*ForSequenceClassification` config with one label,
  decides the category over a `text-classification` tag when reranker
  evidence corroborates it (see Fixed), and such a tag no longer blocks
  `rerank` for a recorded reranker.
- `start_model_conversion` direction `gguf_to_ranking_gguf` derives a llama.cpp
  ranking head into a copy of a causal-LM reranker GGUF that shipped without
  one (for example zerank-2 and some Qwen3-Reranker quantizations), from the
  model's recorded `LogitScore` declaration. Architectures whose llama.cpp
  rank pooling cannot use such a head are refused with the reason
  ([ADR 0006](docs/adr/0006-derived-ranking-heads.md)). The base conversion
  environment now also needs `jinja2`; re-run conversion setup.
- Runtime profiles can pin an installed runtime version
  (`runtime_version`), so llama.cpp, Torch and other managed runtimes can run
  instances of different versions at the same time. A profile without a pin
  follows the runtime's active version, as before. Saving a pin that is not
  installed, or launching a profile whose pinned version was removed, is
  refused with the reason. Running instances report the version they started
  from in `RuntimeProfileStatus.runtime_version`.
- `get_runtime_providers` reports each runtime provider's app id, whether it
  is version-managed in this build, and its supported provider, device and
  management modes. The desktop app derives its version panels and runtime
  profile editor choices from it instead of hard-coded lists, so ONNX Runtime
  profiles now offer GPU.
- Installing an ONNX Runtime CUDA build (`+cuda12`, `+cuda13`) also installs
  the NVIDIA CUDA runtime, cuBLAS, cuFFT, cuRAND, NVRTC, nvJitLink and cuDNN
  libraries it loads, into `cuda/lib` of that version, and the version's ONNX
  host starts with its library search path pointing there. Which packages and
  version ranges a build needs comes from the `cuda` and `cudnn` extras of the
  matching `onnxruntime-gpu` release, read from PyPI or Microsoft's
  `onnxruntime-cuda-12`/`onnxruntime-cuda-13` feed; Pumas then takes the
  newest compatible NVIDIA wheels on PyPI, with no pinned versions. The wheels
  download with the release archive through the shared acquisition path
  (resumable, each verified against its published SHA-256), and a retried
  install keeps the set it started with. Only shared libraries and licenses
  are kept; `cuda/libraries.json` records their source and digests, and
  removing the version removes them. A build without usable metadata (CUDA 12
  builds from 1.30, CUDA 13 builds before 1.28, as published today) is refused
  with the reason, and the reason names the builds that install instead. The
  version listing gives each CUDA build an `installAvailability` (`checking`,
  `available`, `unavailable` with `unavailableReason`, or `unknown` when the
  indexes could not be read, which leaves install to decide) and reports
  `availability_pending` while any check runs; the desktop app shows
  "Checking…" or the reason in place of Install and lists again until nothing
  is pending. These lookups are kept until the package indexes change or the
  list is refreshed. The NVIDIA driver remains
  the operating system's. CPU builds are unchanged. See
  [ADR 0009](docs/adr/0009-onnx-runtime-downloaded-runtime.md#amendment-2026-11-12-cuda-libraries).

### Changed

- `ModelImporter::import` and `import_with_progress` require the lifecycle-owned
  `ModelLibrary` from `PumasApi` or `PumasLibraryInstance`; a directly
  constructed library returns `PumasError::Config` before staging.
- `ModelImporter::discover_shard_recovery[_async]` returns a typed read-only
  report; `recover_incomplete_shards[_async]` is deprecated and never starts
  an inferred download.
- Library merge refuses copied imports whose publication receipt is bound to
  their current library root.
- A model's category is metadata: re-detection never moves a model or changes
  its ID for a category change (only a family change still moves it).
  Detection prefers file facts and architectures over task tags: a GGUF
  decision head makes a decision model, `...ForASR` architectures are audio,
  video tasks are video, and a disagreeing task tag requests review instead of
  overruling. The library's rule tables are updated in place on open.
- Older download metadata requires an explicit offline schema-7 upgrade with
  stopped-reader/writer confirmation and an exact metadata-only backup.
- Hugging Face detail resolution follows explicit model selection; cached
  discovery and live download authority remain distinguishable.
- Typed operation errors always carry a human-readable `message`, echo the
  caller's `request_id` whenever it is readable, and use an HTTP status that
  matches the error code. Provider failure reasons reach the caller with
  credential-shaped text redacted.
- `/v1/model-operations` has one request grammar: `capability`,
  `semantic_task` and `options` are optional selectors, and every request
  accepted before remains valid.
- Responses may gain fields, capabilities and enum values within contract
  version 1; consumers must ignore what they do not use.
- Limits come from the serving runtime: `max_tokens` is bounded by the served
  context, ONNX batch limits apply only to ONNX, and requested embedding
  dimensions are applied by Matryoshka truncation when a provider ignores them.
- `/v1/models` lists each model ID once, with its serving profiles.
- Desktop Torch install choices, saved probe results, startup trials and
  alternative wheels are declared once by the backend and validated from that
  declaration. The saved probe result carries only the checks the desktop shows.
- Managed Torch runtimes no longer install from a fixed package lock. The
  fixed v2.9.1 preset and its embedded lock are replaced by verified
  combinations (`torch-server/runtime/verified-runtimes.json`), which the
  install dialog offers as shortcuts that resolve current package versions; a
  runtime is reported as verified only when every package the combination
  records is installed at exactly the recorded version (an absent recorded
  package fails the match). Verified is a version comparison, not a hash or
  provenance claim. The FLUX.2 and Nunchaku image adapters name their packages without
  version pins, and Nunchaku is a regular adapter choice, offered and accepted
  only for the selection its wheel supports (Torch v2.9.1, cu130, Python
  3.12). Install options list such adapters in `adapterRequirements`. Runtimes installed
  from the preset keep working. Torch install options replace
  `bundledPresetAvailable` and `preset` with `verified`.
- Torch runtimes run the sidecar shipped with the running Pumas instead of a
  copy written into the runtime at install time, so upgrading Pumas updates
  the sidecar for every installed runtime without a reinstall. Pumas writes it
  once to `launcher-data/torch-sidecar/<version>-<digest>/` and every runtime
  version launches from there; a runtime holds only its Python environment,
  packages and records. Before each launch Pumas checks the runtime's
  interpreter and startup packages against the sidecar's floors (never pins)
  and refuses an incompatible runtime with every reason. Sidecar copies in
  runtimes installed earlier are no longer run and are left in place.
- Desktop update streams (model library, downloads, runtime profiles, serving
  status and status telemetry) are validated against the backend's declaration.
  A rejected desktop payload says which field and rule failed.
- Updated Electron to 43.8.1, Vite to 8.3.5, `lucide-react` to 1.67, undici
  to 6.29.1 and 7.30.1, `rusqlite` to 0.41, `rustls` to 0.23.46, `nix` to
  0.31, `windows-sys` to 0.61, `base64` to 0.23 and `rand` to 0.10.
- Rejections carry reasons: typed RPC refusals name the offending field,
  pre-handler HTTP refusals return `{"error":{"code","message"}}`,
  `request_limit` refusals name the bound, gateway and IPC capacity refusals
  say what failed.
- Additive wire fields: `stop_ollama`/`stop_torch` report `skipped` processes
  with reasons; `health_check` echoes `launch_nonce`; Hugging Face search rows
  carry `observedAt` and `cached`; ONNX embedding descriptors advertise the
  model's `input_tokens` limit and image capabilities their decode bounds;
  `preview_torch_runtime` accepts `verified_versions` to install a verified
  combination's recorded versions.
- The desktop decodes credential, import, delete, runtime-profile, serving,
  HF search and status pull traffic with Rust-exported contracts, restarts a
  backend that fails three health checks, and reports update-stream loss.
- The renderer shows load failures, cache age and recovery reasons instead of
  silent defaults, and backs off installation polling on transport failures.
- The `hf-client` and `gpu-monitor` features gate behavior; ONNX work runs off
  the async executor and derives its token limit from the model config.
- Model index records its schema version and refuses unknown ones;
  versions metadata changes under one write lock; review edits whose
  `metadata.json` write was interrupted are replayed.
- `OllamaClient::new` and `VersionManager::version_path` return `Result`.
- Updated `tokio` to 1.54.1 (with `mio`, `socket2`, `tokio-macros`), `zstd`
  to 0.13.4, `zstd-safe` to 7.4.0 and `ctutils` to 0.4.8, clearing
  RUSTSEC-2026-0385, -0386 and -0391 to -0406.
- The generated desktop contract is one shared workspace package
  (`packages/desktop-contract`) instead of identical copies in the Electron
  and frontend trees; the packaged app still bundles it into the preload.
- Changing a runtime's active or default version no longer requires stopping
  its running profiles; they keep the version they started from, and the
  change applies to new launches. Removing a version is refused only while an
  instance runs that version, and the refusal names the profiles to stop.
- ONNX Runtime is a downloaded, version-managed runtime like llama.cpp and
  Torch, and no Pumas package bundles it: desktop packages and headless
  inference archives alike. The ONNX Runtime panel lists official
  `microsoft/onnxruntime` releases that support the C API Pumas uses (1.24 or
  newer) as CPU, CUDA 12 and CUDA 13 builds for the host, installs them through
  the shared, resumable and verified download path, and tracks installed,
  active and default versions.
- Each ONNX Runtime profile runs its own ONNX host process (`pumas-rpc
  --onnx-host`) that loads the version the profile launches, so profiles on
  different versions serve at the same time and switching a profile's version
  restarts only that host, never Pumas. A profile's device mode selects the
  build's execution provider (CPU, CUDA, or CoreML on macOS); a provider that
  cannot initialize, or a missing runtime, refuses the launch with the reason.
  For CUDA the reason says whether the NVIDIA driver is missing, too old for
  the build, or present while the CUDA runtime or cuDNN libraries installed
  with the version did not load (reinstall the version); the driver stays the
  operating system's, and Pumas only points at NVIDIA's download. Hosts run with ONNX Runtime telemetry disabled
  (`ORT_DISABLE_TELEMETRY=1` and telemetry events off), so ONNX Runtime
  creates no device id or telemetry database in the user cache.
  Serving launches the profile's host when needed. `ORT_DYLIB_PATH` remains a
  developer override. See
  [ADR 0009](docs/adr/0009-onnx-runtime-downloaded-runtime.md).
- Headless inference archives contain only `pumas-rpc`, its license and
  notices, the protocol schema and build record; their manifest is schema 2
  without the `runtime` record, and schema-1 manifests are refused with the
  reason. Release SBOMs list no bundled runtime.
- Torch runtime wheels now download through Pumas's shared acquisition
  owner, the one llama.cpp archives use, instead of through pip. A dropped
  connection resumes from the bytes already received, and a failed install
  keeps those bytes so the next install continues them. Each wheel is checked
  against the SHA-256 its index publishes before pip installs it offline from
  the local file. The resolver still chooses every version. Previously, pip
  discarded a partial wheel when its retries ran out, as it did with 415 MB of
  a 540 MB Torch wheel during a DNS outage.
- A Torch install that cannot use shared acquisition keeps pip's downloads
  and writes the reason in its installation log.
- Every Torch install now carries all general modalities: the text (with
  Jinja), image and audio packages resolve together at current releases.
  Image generation, Cohere ASR and text models no longer depend on which
  adapter was picked at install time. Nunchaku is the only optional extra,
  because its wheel is qualified to one Torch and Python pair. A modality
  whose packages have no compatible wheel is left out with its reason instead
  of failing the install; the Cohere ASR Transformers floor is a floor, not a
  pin, and yields to an older Torch or a chosen tested combination.
- Installed Torch runtimes report capabilities from what their install probe
  could import, each available, unavailable (with the reason) or unknown for
  runtimes probed before this change. The install dialog shows the general
  modalities and extras the backend reports, and "verified combinations" are
  shown as tested-as-working evidence.

- HTTP now uses reqwest 0.13 (still the operating system's TLS stack with its
  root certificates, now able to negotiate TLS 1.3) and the RPC server uses
  axum 0.8. A redirect that changes scheme now drops sensitive headers.

### Deprecated

- The `adapter` parameter of `preview_torch_runtime` is still accepted and
  mapped (`none`, `flux2` and `cohere-asr` select the general install,
  `nunchaku` the Nunchaku extra). Send `extras` instead; a removal will be
  announced separately.

### Removed

- `network::DownloadManager` and `DownloadProgress`, `NetworkManager::execute`
  and `CacheStrategy`'s `allow_stale_on_offline`/`max_stale_age`.
- `OllamaVersionManager`, `ProcessManagerFactory` and the app-manager
  `process` module.
- Dead renderer modules, the superseded 0.7.0 and 0.8.0-rc.1 attribution
  sets, and the flake8 configuration.

### Fixed

- A library whose llama.cpp (or other runtime) install was recorded before
  0.8.0 no longer fails to open with "Consumer receipt does not match its
  acquisition" after a reboot renumbers its drive. Such an install's receipt
  named its folder by a raw device number, which a later boot can translate
  to a different volume than its saved record. The receipt now adopts its
  record's folder identity when both name the same folder and target.
- Torch installs on Windows no longer fail with "Resolved Torch artifact is
  not the acquired local wheel". The resolver compared the path pip reported
  for the verified Torch wheel with the acquired file's path, and a Windows
  file URL and resolved path can spell one file differently. A wheel of the
  same name now also matches when pip reports the SHA-256 the acquired wheel
  was verified against.
- Interrupted Hugging Face downloads resume. Hugging Face's CDN returns the
  signed URL's parameters in a different order on each redirect, which made
  every resume fail with "HTTP continuation representation or resource
  changed".
- Local imports keep the Hugging Face `repo_id` the caller gives them;
  copied imports other than Diffusers bundles had stored `repo_id: null`.
- Vision-language models published as `image-text-to-text` (Gemma, Qwen VL)
  are available for chat and image-to-text instead of reporting a task mismatch.
- A model directory's primary file is never its multimodal projector, which
  had launched EmbeddingGemma 2's projector as the model and broke llama.cpp
  router catalog generation.
- llama.cpp embedding and reranking models launch in embedding/reranking mode
  in dedicated profiles too, with a micro-batch that fits whole inputs: the
  served context when the profile sets one, otherwise 8,192 tokens, never more
  than the model's trained context. Ollama embedding models load through
  `/api/embed`.
- Non-causal llama.cpp decision models such as Laya get the same whole-input
  micro-batch; inputs over 512 tokens were refused.
- Serving a reranker GGUF that has no ranking head (`cls.output.weight`) is
  refused with a reason instead of returning meaningless scores.
- Saved download state that this version cannot read (for example, fields
  written by a newer Pumas) no longer stops the backend. The library, models
  and inference start, downloads are disabled without rewriting that state,
  and the reason is shown in a status banner.
- A backend that cannot start reports why, and the desktop recovery screen
  shows that reason instead of guessing. The startup diagnostic is read across
  builds, ignoring fields it does not know.
- Offer explicit recovery for moved legacy download files in the running desktop,
  preserving files and failed-attempt history while releasing exact download custody.
  First confirmation upgrades the HF partition and warns older direct readers.
- Close read-only desktop update streams without falsely failing instance shutdown.
- Desktop startup failures keep recovery and metadata upgrade actionable,
  including small windows and failed replacement startup attempts.
- Startup preserves retained downloads whose destination folders are missing,
  without recreating folders or finalizing absent outputs.
- Receipt-bound GGUF selection survives owned library moves, and explicit
  headless legacy-schema preflight avoids creating a new failed owner claim.
- Candidate packaging selects notices matching the current source version.
- A failed Torch startup trial reports why the managed launch failed.
- A desktop update that fails validation is no longer dropped silently, which
  had left views stale; the reason is reported and the view reloads.
- Version managers list stable releases only, and of each major.minor only
  its newest patch (`v1.1.3` hides `v1.1.2`; `v1.2.0` stays listed). Installed
  versions are always listed. A tag with a pre-release part (`v0.21.3-rc0`) is
  a pre-release even when GitHub does not flag it, so it no longer counted as
  the newest patch.
- Opening a version manager after its release cache is an hour old shows the
  cached list at once and refreshes it in the background, instead of waiting
  for GitHub. The new-version indicator compares the newest stable release, not
  whichever release GitHub lists first (for llama.cpp, a pre-release build).
- Orphaned Hugging Face downloads resume under their recorded commit; repo
  IDs are validated on every metadata read; a corrupt tree cache is refetched;
  unbounded retry settings are refused.
- Model and package-facts removals commit with their update events; search
  setup is atomic; corrupt rows and search failures surface as errors.
- The legacy JSON writer syncs its directory and backup.
- The Torch sidecar stays responsive during generation and refuses unsafe work
  with reasons; externally referenced models stay loadable by Torch.
- The local HTTP consumer ships the capability-descriptor schema it pins.
- Torch embeddings now apply the Dense and LayerNorm modules a model declares
  after pooling (EmbeddingGemma: Transformer, Pooling, Dense, Dense,
  Normalize) from the weights in its package. Before, they were skipped and
  the vectors were silently wrong. Declarations record each module's
  directory, role and layer (`module_details`); a module a runtime does not
  implement is refused at load with the reason. Records written earlier
  carry no layer, so such a model is refused until its declarations are
  resolved again.
- ONNX Runtime reads a graph's pooled `sentence_embedding` output when the
  model declares stages after pooling, instead of re-pooling token states and
  dropping those stages, and refuses graphs that do not export one.
- ONNX Runtime rerank applies the model's declared activation, as Torch does.
- Torch text requests the sidecar refuses (an empty input or document list,
  a blank query, too many items) return 400 with the reason instead of 502.
- One-label classifier heads (a `*ForSequenceClassification` config or a GGUF
  `cls.output.weight`) are recorded as rerankers only with reranker evidence
  beside them (a reranker tag or name, a CrossEncoder package, or recorded
  CrossEncoder/`LogitScore` declarations). Alone they are low-confidence
  rerankers that an explicit task tag overrides, so reward and regression
  heads keep their category.
- Declarations are read from the source repository at the commit its files
  were downloaded at, not its current `main`; a lineage repository that fails
  to read no longer ends the search; and recording them changes only the
  `sentence_transformers` field, so edits made during the fetch are kept.
- The declarations reactor no longer stalls the update feed behind a fetch,
  rescans the library when the feed lags, abandons transfers that stop
  delivering data, and stops at shutdown. It resolves only embedders,
  rerankers and decision models.
- Acquisition workspace identities persist the reboot-stable volume instead
  of the raw device number; identities persisted earlier are translated when
  read.

- One malformed library record no longer makes the whole library unavailable.
  `get_models` and catalog search leave the record out and list it in
  `unavailable_records` with the model ID and the reason; the library view
  shows those records beside the models that loaded.
- A copied import no longer gets stuck Ready on disk but Pending in the index
  when a metadata refresh overlaps its hash pass. Imports already stuck that
  way can be finished with `finish_retained_import`, or with "Verify and
  finish import" in the library view, which first re-verifies the confirmed
  receipt and rehashes the payload. `unavailable_records` now carries the
  library's diagnosis `code` and a `recovery` when a repair exists
  ([ADR 0008](docs/adr/0008-retained-copied-publications.md)).
- A failed download keeps its failure reason across restarts. Downloads that
  failed before this change say so, instead of showing no reason.
- Torch runtime installs no longer fail on a slow connection because a stage
  ran longer than an hour. A stage now fails only after 30 minutes with no
  new downloaded bytes and no install-log output, and the error says so.
- A failed Torch install no longer makes the next start refuse the library
  ("instance is already running" with a dead pid). The failure was reported a
  second time at shutdown, which left the instance registered. Leftovers from
  a failed Torch install are durably marked and cleaned at the next start.
- A library left registered as open by a Pumas process that was killed or
  crashed no longer needs hand-editing the registry. Startup reports it as a
  `stale-instance` failure with the entry's details, and the desktop offers
  "Release Entry": after you confirm, Pumas re-checks that the library's lock
  is free, the process is gone and the entry is unchanged, removes only that
  entry and opens the library. Headless users can run `pumas-rpc
  --release-stale-instance`. Pumas still never replaces such an entry on its
  own.
- On Linux, file identities recorded for downloads and copied imports name
  the filesystem by its UUID instead of its device number, which the kernel
  can reassign at boot (an NVMe partition moved from 259:6 to 259:8).
  Identities recorded before this change are translated when read, so records
  from the current boot keep matching.
- A retried ONNX Runtime CUDA install no longer stays stuck when a CUDA library
  wheel it selected earlier has been removed from PyPI (its project, listing
  or file answers not found). The retry resolves the libraries again,
  withdraws the earlier unfinished download, reuses the finished downloads the
  new selection still names after verifying them, and records why in the
  install log. A server error or network failure keeps the earlier selection,
  and a retry checks only the wheels it still has to download. A retry whose
  kept selection cannot be read or no longer applies replaces the earlier
  download the same way instead of failing on it.
- A Hugging Face download whose GGUF declares a llama.cpp decision head
  (`<arch>.decision.type`, as Kev does) is classified `decision` before it
  downloads. The download preflight reads only the metadata headers of the
  same files classification reads after download (top-level, non-projector
  GGUFs, first shard of a split package) with bounded HTTP Range requests, so
  a `config.json` or task tag no longer files it as `llm`. A header that breaks
  the GGUF metadata bounds is logged with the reason and the download is
  classified from repository metadata; for a pinned revision a failed header
  read fails the plan instead of changing its model ID. Replays of durable
  bound targets keep the category their model ID was recorded under, so
  existing bindings such as Kev under `llm/` stay valid. GGUF identification
  now reads every model key, rather than stopping after 100 keys.
- Reclassifying the library while a download holds the library root defers
  the affected models (`ReclassifyResult.deferred` and
  `FfiReclassifyResult.deferred`, with the reason) instead of reporting
  "Download library root is busy" as an error, and runs again once the
  download releases the root.
- A paused Hugging Face download that already published some regular
  (non-LFS) files can resume. Those files have no published SHA-256, and the
  resumed download refused them with "Existing selected file … has no verified
  receipt or supplied checksum". Each file a download publishes now gets a
  durable receipt first, so a resumed download recognizes its own files without
  downloading or hashing them again. Downloads started before this change have
  no receipts: Pumas transfers such a file again from the same immutable
  revision and keeps the existing copy when it is byte-identical, retrying
  within the same resume if that transfer is cut off. A partial copy left by an
  earlier refusal is discarded when all of its bytes are already in the final
  file. A file that really differs, or one a receipt-keeping download did not
  publish, is still refused with both files kept and their sizes and SHA-256
  values in the reason.

- Resuming a download right after it completed no longer fails with "A
  download or another operation is using this model library". The work that
  finishes a completed download still holds the library root for a moment,
  and resume reported that as busy. When the root is busy and the download is
  completed or cancelled, resume now answers "not resumable" instead.

### Security

- Third-party telemetry is disabled in every runtime and conversion process
  Pumas starts (`HF_HUB_DISABLE_TELEMETRY=1` and `DO_NOT_TRACK=1`, which cover
  huggingface_hub, Transformers, Diffusers and sentence-transformers, and
  `ORT_DISABLE_TELEMETRY=1` for ONNX Runtime), even when the user's
  environment enables it.
- Runtime and conversion processes run with `HF_HUB_OFFLINE=1`, so Hugging
  Face libraries read only the files Pumas downloaded into the library and
  never fetch missing ones into their own cache. The Sherry conversion script
  now also loads with `local_files_only=True` and without remote code.
- The desktop keeps every renderer on the bundled app: child windows,
  off-app navigation, webviews and browser permissions are denied, links open
  in the system browser, and every IPC handler checks its sender. Packaged
  builds ignore `--dev`, `--debug` and `PUMAS_RPC_BINARY`, ship no DevTools,
  source maps or declarations, and the shipped CSP drops loopback
  `connect-src`.
- The desktop launches the backend on port 0 with a fresh launch nonce and
  accepts only its own nonce-bound readiness; the backend exits when the
  desktop dies (`--exit-on-stdin-eof`).
- Owned runtime children start from an environment allowlist; `LD_PRELOAD`,
  `PYTHONPATH`, credentials and the inherited `LD_LIBRARY_PATH` are no longer
  passed.
- Legacy runtime stops and running checks act only on processes whose PID
  identity record matches the live process; a command-line sweep and bare or
  reused PIDs are never signalled.
- Ollama installs only from publisher-SHA-256-verified archives; Torch
  installs only from a validated per-install hash lock
  (`--require-hashes --no-deps`); dependency installs never use the `python3`
  on PATH; version tags that escape their directory are refused.
- Managed Torch sidecars require a per-backend token and confine model loads
  to the library's roots. The token is sent only to a sidecar this backend
  launched and is currently running; a caller-named Torch `connection_url` or
  any other server never receives it. Loopback provider traffic never uses a
  proxy and provider clients follow no redirects.
- Credential-less `http://` artifact sources on a network host are fetched
  over `https` first and fall back to the plaintext URL, with a logged
  warning, only when the HTTPS attempt gets no HTTP response. Loopback
  sources are unchanged and credentialed plaintext stays refused.
- Public error redaction handles control characters, labelled values, JSON
  pairs and `Basic` credentials. The HF token is written atomically with mode
  0600 and `registry.db` is owner-only on Unix.
- `pumas-rpc` bounds open connections (30 s request head, 256 connections)
  and serves with no plugins instead of loading them from a shared temp
  directory.
- Release builds scan dependencies (`cargo-deny`, `pnpm audit`, `pip-audit`):
  advisory on pull requests, blocking for tags and candidates.
- Managed runtime ZIP archives are read with `zip` 9.4, which fixes
  GHSA advisories for symlink-target exhaustion, AES HMAC bypass and
  dual-header parser differentials. An Ollama ZIP entry whose path would leave
  the install directory now rejects the archive instead of being written
  outside it.
- The development `torch-server/requirements.txt` floors for torch,
  transformers, fastapi and accelerate are raised past known advisories
  (development input only; not shipped). The Pantograph guard interop
  harness, whose vendored dependency lock carried zip and PyO3 advisories,
  is removed; its Pumas-side checks are covered by core tests.

## [0.7.0] - 2026-09-17

See the [0.7.0 release](https://github.com/MrScripty/Pumas-Library/releases/tag/v0.7.0)
for capabilities, upgrade guidance, and scope.

### Added

- Headless build/run paths independent of the desktop, with independent GUI and inference selections.
- Thirteen-file release distribution: full desktop installers, no-inference
  desktop installers, and headless no-inference RPC archives for Linux,
  macOS, and Windows, all assembled and inventoried by CI.
- Model Intent API, immutable upstream revision resolution, and durable consumer model declarations.
- Backend-owned conversion setup, cancellation, recovery, and FP8/NVFP4 Safetensors output.
- In-process ONNX Runtime embeddings and optional Torch image-generation adapters.
- Pre-tag CI rehearsal, independent headless QA, and exact installer inventory checks.

### Changed

- Strengthened explicit library ownership, download mutation exclusion, cancellation, and restart reconciliation.
- Expanded backend-owned runtime and serving state, gateway routes, and event contracts.
- Bumped the package-facts contract to version 2 for structured model inspection data.
- Aligned release versions at 0.7.0; retained the Node 24.15.0 toolchain pin.
- Updated the desktop runtime to Electron 43.7.0, removing the legacy ZIP extractor.
- Replaced obsolete crate/binding release assembly with desktop candidate artifacts matching the artifact plan.

### Fixed

- Improved managed llama.cpp readiness, router reconciliation, context configuration, and sibling vision-projector discovery.
- Hardened Hugging Face acquisition, destination validation, and recovery.
- Updated vulnerable Rust and JavaScript dependencies, including the Electron runtime and packaging tools.
- Repaired conversion and mutation-authority QA fixtures and canonical path handling in recovery fixtures.

## [0.6.0] - 2026-05-06

### Added

- Selected artifact identity across download metadata, persisted package facts, frontend download state, migration dry-run reporting, and contract documentation
- Model-library update notification streams from the core update feed through RPC, Electron preload, and frontend subscriptions
- Backend download snapshot publishing and streamed model-download updates through RPC, Electron, and the React model manager
- Local runtime profile contracts, persistence, update streams, guarded profile operations, managed launch/stop commands, and profile-scoped Ollama model actions
- Managed Ollama and llama.cpp runtime profile support, including launch environment derivation, binary override preparation, provider routing, router catalog generation, presets, and dedicated llama.cpp profile launch flows
- Runtime profile settings and model route editors in the frontend, plus profile subscription hooks and route endpoint resolution
- Fast model selector snapshot contracts, index projections, direct API and read-only model-library access, batch selected-model hydration, and IPC/local-client selector APIs
- Local instance endpoint registration, ready-instance discovery, and local model-library update streaming for explicit local clients
- Status telemetry update streams bridged through Electron and consumed by the frontend

### Changed

- Reworked API ownership so local clients are explicit and UniFFI API bindings are owner-only, removing stale utility, model, runtime, and migration client fallback branches
- Replaced several polling paths with pushed subscriptions for model-library updates, download state, runtime profiles, and status telemetry
- Routed Ollama list, load, and model actions through runtime profiles while preserving default singleton behavior
- Scoped active download indicators, local download rings, recovery state, and full-repository progress identity by selected artifact
- Preserved artifact slug separators and exposed planned migration action kinds for clearer migration review

### Performance

- Cached system resource snapshots and app-liveness reads to reduce repeated status work
- Bounded backend runtime worker threads used by RPC runtime paths
- Lightened telemetry stream update payloads and removed the idle telemetry sampler
- Added selector snapshot timing coverage and local selector snapshot latency measurement

### Fixed

- Artifact migration now honors checkpoint move paths, preserves artifact marker identity, validates mixed and partial artifact directories, blocks unsafe moves with model-id references, remaps references during moves, and reports skipped split partials and orphan payload handoffs
- Model-library integrity updates now refresh stale FTS5 triggers, advance update feeds for producer repair paths, refresh models after migration execution, and emit selector-visible summary updates
- Partial downloads are now separated from complete GGUF variants, routed to incomplete rows for bundle resume state, ignored for duplicate repository warnings, and protected against duplicate partial artifact creation
- Hugging Face GGUF handling now preserves same-quant variants
- Download recovery now preserves artifact scope, keeps full-repository progress identity stable, and aligns the download update notification contract
- RPC now populates in-place import download requests, preserves refresh-model-index responses, and streams model-library updates from the core bus
- Runtime and UI fixes cover release normalization, unsupported profile update stream throttling, Ollama install binary validation, aggregated runtime download status, and refined install version lists
- Stopped model-library watcher access from creating a feedback loop
- CI now satisfies Rust 1.92 verification and current frontend lint rules

### Documentation

- Added and reconciled implementation plans for artifact identity migration, model-library integrity refresh, fast selector snapshots, backend telemetry streams, idle CPU remediation, and local runtime profiles
- Documented selected artifact identity contracts, local runtime profile contracts, explicit client role inventory, selector snapshot fixtures, and updated architecture/API README coverage

## [0.5.0] - 2026-05-03

### Added

- Package-facts APIs for summary snapshots, lazy package-facts resolution, model-reference resolution, update events, and persisted update-feed cursors
- Rich package evidence for import and execution review, including tokenizer diagnostics, special tokens, generation defaults, custom code requirements, auto-map and processor metadata, adapter/quantization/shard facts, sibling files, class references, source-repository evidence, and missing declared shards
- Hugging Face search and model-library compatibility hints for MLX, vLLM, unsupported backends, and unresolved/canonicalized Pumas model references
- Electron/RPC contract validation, plugin endpoint bridging, request schemas, empty-parameter handling, and preload drift tests
- Standards adoption, release-artifact, native-bindings, desktop-RPC, workspace ownership, and audit documentation, plus release-version, dependency-ownership, commit-message, README coverage, and file-size checks

### Changed

- Refactored Rust runtime paths to move blocking filesystem and metadata work off async request paths, isolate path validation at API/RPC/UniFFI ingress, own background task handles, and cap RPC in-flight concurrency
- Split the frontend app shell, import workflow, model rows, version controls, mapping previews, metadata modals, install dialogs, download state, and API type contracts into smaller tested modules
- Split UniFFI bindings into focused API and FFI type modules while tightening native binding input validation
- Updated launcher and release flows to run from current build outputs without requiring toolchain dependencies in packaged release launches
- Updated README and workspace documentation for the current build, launcher, Rust, frontend, Electron, scripts, torch-server, and native-binding workflows

### Fixed

- Hardened desktop IPC, RPC CORS, Torch sidecar access, LAN listener policy, path canonicalization, writable target probes, native import paths, migration/recovery targets, and direct file/open operations
- Restored frontend reliability for library download progress rings, inactive download indicators, cleaned metadata fallbacks, link-health rendering, app icon assets, model preview limits, failed shortcut rollback, and native accessible controls
- Corrected package-facts cache invalidation, metadata projection cleanup, library size calculation, proxy link exclusions, and unresolved library-path handling
- Fixed launcher dev-run backend artifact selection, release checksum digest exclusions, ComfyUI temp directory handling, Windows symlink test permissions, Rust/frontend CI failures, and write-target path canonicalization coverage

## [0.4.0] - 2026-04-13

### Added

- Shared cross-platform launcher core with consistent Bash and PowerShell lifecycle flows, including bounded `--release-smoke` verification
- GitHub release checks and download prompts in the desktop updater flow
- UniFFI C# smoke verification and release-packaging scripts for generated bindings and native artifacts
- Packaged-app fallback flow that lets users choose and persist an existing library root when no library is detected automatically

### Changed

- Moved workspace tooling ownership and CI bootstrap flows to the pinned pnpm/Corepack contract across frontend, Electron, and launcher workflows
- Refined desktop shell defaults and header interactions, including default window sizing, drag behavior, and feature-split production frontend bundles
- Updated repo-facing documentation for current cross-platform setup, launcher usage, and contribution workflows

### Fixed

- UniFFI download request drift that broke `pumas-uniffi` builds
- Packaged desktop launcher root detection, shortcut relocation, and release GUI startup behavior
- Linux CI Electron smoke execution under sandboxed GitHub runners
- Reconciliation, registry/test isolation, and canonical path handling across Linux, macOS, and Windows CI
- Tokio example runtime configuration so documented examples compile with the pinned workspace runtime features

## [0.3.0] - 2026-03-09

### Added

- Shared library IPC operations and primary-instance reuse across processes
- External and library-owned diffusers bundle import support, including bundle-aware execution descriptors
- Bundle component previews in import flows and richer model metadata in the frontend
- Partial download staging, resume orchestration, and migration reporting
- Recommended backend hints and canonical reranker model type support

### Changed

- Improved model classification and metadata projection to rely on SQLite-backed library data
- Expanded Hugging Face bundle lookup, hydration, and dependency autobinding flows for imported models

### Fixed

- Release validation and frontend lint/test coverage for packaged builds
- IPC test stability when loopback sockets are restricted by the host environment
- Cross-platform execution path normalization for macOS and Windows CI
- Model type preservation during index rebuilds, partial migration handling, and download recovery

## [0.2.0] - 2026-02-28

### Added

- Core model library with SQLite-backed index and full-text search
- HuggingFace model search, download, and multi-file import pipeline
- In-place import and orphan model recovery at startup
- Download provenance tracking and shard recovery
- TCP IPC (JSON-RPC 2.0, length-prefixed frames) for cross-process library discovery
- Library registry for instance convergence across processes
- Library merger for consolidating duplicate libraries with hash-based dedup
- Model format conversion module with quantization backends (llama.cpp, NVFP4, Sherry)
- Process management for ComfyUI and Torch inference servers
- GPU monitoring via nvidia-smi
- Ollama model management integration
- Torch inference server with Python backend
- App manager with version management for ComfyUI and PyTorch
- JSON-RPC server (`pumas-rpc`) for Electron frontend
- UniFFI bindings for Python, C#, Kotlin, Swift, Ruby, Go
- Rustler NIFs for Elixir/Erlang
- Electron desktop application with React frontend
- Cross-platform support: Linux x86_64, Windows x86_64, macOS ARM
