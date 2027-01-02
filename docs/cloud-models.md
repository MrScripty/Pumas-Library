# Cloud models

Pumas can use models that a provider runs: OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama Cloud and Community Tokens' gateway. The provider bills your account. The decisions are in [ADR 0018](adr/0018-remote-providers-access-policy.md), and the API is in [model operations v1](contracts/model-operations-v1.md).

> **Only OpenRouter has been used with a real account, and only its free models** (December 31, 2026 and January 1, 2027). Whole and streamed answers came through Pumas's `/v1` address and through Community Tokens, and Pumas recorded the cost of $0.00 that OpenRouter reported. Not yet checked with a real account: what a paid request costs, a stopped answer, tool calls, images, and every other provider. Those were built from the providers' public documentation and tested against servers that answer in the documented form. Make the checks below with a small budget before you rely on the figures.

## First checks with a real key

Do them for each provider you want to use. They should cost a few cents.

1. **Limit the key at the provider first.** If the provider offers a spending limit for a key or a project, use a new key with a limit of a few dollars. That limit holds even if Pumas counts wrongly.
2. **Turn the provider on** on the **Cloud models** page, enter the key, and set a budget of $1 a month there. Compare the price of one or two models with the provider's own price page.
3. **Ask one short question.** Turn on **Use its models here**, open a cheap model, set **Max tokens** to 2,000 and choose **Run**. Many models think before they answer, and that counts too: with a limit of 50 they stop before the answer begins. On the **Usage** page, compare the tokens, the cost and where the cost comes from with the provider's own usage page. Some providers show a request there only after minutes or hours.
4. **Stream an answer, and stop one in the middle**, from an app that uses Pumas's `/v1` address. The stopped one should count as unsettled, with its whole reservation charged. The provider's figure should be the same or lower.
5. **Let a budget refuse.** Set the budget to $0.000001 and ask again. Pumas should refuse with `budget_exceeded`, and the provider's usage page should show no new request. Community Tokens charges nothing, so there use a budget of 1 request and ask twice.
6. **Try what you will use:** a tool call and its result, an image in a prompt, or a model that thinks before it answers.
7. **Compare the sums after a day**, before you raise the budget. If the provider shows more than Pumas, turn the provider off and report it with both figures. Leave out the key.

## Finding a model

Above a provider's models you can filter and sort them. Each control appears only when the provider's list states what it needs.

- **Free** shows models whose provider charges nothing for input and output and states no other charge. A model that charges per request or per image is not free, even if its tokens cost nothing. Neither is one with a price that Pumas could not read, or one where your own price is in use. Extras that a request asks for, such as OpenRouter's web search, can still cost money, and providers can limit how often you may use a free model.
- **Takes** and **Makes** filter by text, images, audio, video, embeddings, or scores and decisions. For a free language model on OpenRouter, choose **Free** and set **Makes** to **Text**. OpenAI and Gemini do not say what their models take or make, and Pumas does not guess it from a name.
- **Sort by** orders by input price, output price, age or context length. Free models come first in both price orders. Models priced in another way, such as per image, come after those with a token price, and models without a price come last.

## Sharing a model with a network

The **Sharing** page can offer single cloud models to the callers of a connector such as Community Tokens. **They are strangers, and you pay for what they ask.** Prompts go to the provider under your account, and to the provider you answer for them. Many providers forbid sharing or reselling access: read the provider's terms, which the page links, before you accept its notice. Accept it for each provider.

- **Set a budget in US dollars for the network itself**, as much as you are ready to lose. A limit on the key at the provider holds even if Pumas counts wrongly.
- **A model leaves the network** when the budget has no room for its longest request, and returns when the budget starts again. A caller who leaves early is charged at all the request could have cost, so a few of them can use up a small budget.
- **Callers can send text only**, and cannot make a model think more than it does by itself. A request with an image, or one that asks for more thinking, is refused with `field_not_allowed`. Asking for little thinking is passed on. Asking for none is passed on when the provider's model list says that the model can do without, as OpenRouter's does for many. Otherwise it is accepted and left out, so the model may think anyway. Callers can ask with `think: false`, `enable_thinking: false`, `thinking: {"type": "disabled"}`, `reasoning_effort: "none"`, or the same in `reasoning` or `chat_template_kwargs`.
- **Some settings are left out** instead of refused, because they change neither the cost nor which model answers: `top_k`, `min_p`, `repetition_penalty`, `repeat_penalty`, an empty list of tools, and settings that ask for nothing, such as `store: false`. `user`, `metadata` and `safety_identifier` are left out too. Every field that Pumas does not know is refused.
- **What was refused** is on the **Usage** page: how often shared callers asked for an image, more thinking, tools, another setting, or a field that Pumas does not know. Nothing that a caller wrote is kept. The caller is told which field it was, when Pumas knows it.
- **Some models cannot be shared**, and the page says why: those without a known price or length, those that search the web at a price, and those that answer with more than text.
- **OpenRouter:** if your account has the web plugin on with **Prevent overrides**, Pumas cannot turn it off for shared requests. Turn that off before you share (see [Web searches](#web-searches)).
- **To stop at once**, turn off sharing, the model, the provider or the budget.
- **Do not share what comes back to you.** Pumas never offers the models of the network itself. It compares addresses only, so it cannot tell when another gateway, or another Pumas, leads back behind an address of its own.

## Web searches

A provider charges for each web search, on top of the tokens. Pumas cannot know beforehand how many searches there will be. So a request that can search, as far as Pumas can tell, fits no budget in dollars or tokens, and no spending cap. It is refused before it is sent, with the reason. A budget in requests still admits it.

- **Most models search only when a request asks for it.** They work under a budget as usual, also those of OpenRouter that list a price for searches, such as its Claude, GPT and Gemini models.
- **Some models search by themselves,** and nothing in a request can stop or limit it: OpenAI's search models, such as `gpt-5-search-api`, and the models on OpenRouter with search built in, such as Perplexity's Sonar. Pumas reads which ones they are from the provider's price page or model list. Until it has read OpenAI's price page once, it does not know. A model without a price then fits no budget in dollars, but it does fit one in tokens. So do not enter a price of your own for a search model, or rely on a budget in tokens, while the **Cloud models** page says that the price page could not be read.
- **Routers choose for you.** OpenRouter's models without a fixed price, such as `openrouter/auto` and `openrouter/fusion`, pass a request on. Fusion asks several models and lets them search. None of them fits a budget in dollars or tokens, also not with a price of your own.
- **OpenRouter can add a search to every request** if the web plugin is on in your account's settings. Pumas turns it off in each request that says nothing about plugins, yours included. It cannot if your account also has **Prevent overrides** on: then requests can cost more than was reserved, so turn that off.
- **To let an OpenRouter model search,** send `plugins` yourself, for example `[{"id": "web"}]`. Only the owner can, and only where no budget in dollars or tokens covers the request.
- **What a search cost** is in the record when the provider reports the cost, as OpenRouter does. The others report at most that a search took place. The cost of such a request is then shown as unknown or unsettled, and never as that of its tokens alone. OpenAI says it only through the pages that an answer cites.

**Anthropic in the US only:** if your workspace has US inference as its default, Anthropic charges 10% more for its newer models than the price that Pumas reserves. The answer says where it ran, so Pumas shows the cost of such a request as unsettled, but it can pass a budget by that 10%.

## What stays charged

Before a request is sent, Pumas reserves the most it can cost. Afterwards:

- The answer says what was used: that is charged.
- The answer broke off, was cancelled, or says nothing usable: the whole reservation stays charged, and the Usage page counts the request as unsettled.
- The provider was not reached, or refused the request with a 4xx status other than 408, or with 503 or 529: nothing is charged.
- The provider gave any other error, such as 408, 500, 502 or 504: the model may have run, so the whole reservation stays charged and the request counts as unsettled.

**Refusals with 503 or 529 need a look.** Providers send these when they are overloaded and did not take the request, so Pumas gives the reservation back. A proxy on the way can send 503 after the model began, and then the provider may bill what Pumas does not count. When a refusal is not charged, its record keeps the status. No page shows it yet. The `sqlite3` command reads it from the ledger, in the `launcher-data/usage` folder of your library root:

```sh
sqlite3 -readonly launcher-data/usage/ledger.db "
  SELECT datetime(started_ms / 1000, 'unixepoch', 'localtime') AS time, provider, model, calls,
         provider_request_id, json_extract(details, '$.refused_with') AS status
  FROM requests WHERE json_extract(details, '$.refused_with') IN (503, 529)"
```

Look for these times on the provider's usage page. A request id is there only when the provider sent one with the refusal, which only OpenAI and Anthropic document. After 35 days the records of a day become totals. These keep the status and the number of requests, but not each one's time and id.
