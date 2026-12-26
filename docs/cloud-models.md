# Cloud models

Pumas can use models that a provider runs: OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama Cloud and Community Tokens' gateway. The provider bills your account. The decisions are in [ADR 0018](adr/0018-remote-providers-access-policy.md), and the API is in [model operations v1](contracts/model-operations-v1.md).

> **No live provider has been used yet.** Requests, streaming, prices, costs and budgets were built from the providers' public documentation and tested against servers on the developer's machine that answer in the documented form. Nobody has sent a request with a real key. Make the checks below with a small budget before you rely on the figures.

## First checks with a real key

Do them for each provider you want to use. They should cost a few cents.

1. **Limit the key at the provider first.** If the provider offers a spending limit for a key or a project, use a new key with a limit of a few dollars. That limit holds even if Pumas counts wrongly.
2. **Turn the provider on** on the **Cloud models** page, enter the key, and set a budget of $1 a month there. Compare the price of one or two models with the provider's own price page.
3. **Ask one short question.** Turn on **Use its models here**, open a cheap model, set **Max tokens** to 50 and choose **Run**. On the **Usage** page, compare the tokens, the cost and where the cost comes from with the provider's own usage page. Some providers show a request there only after minutes or hours.
4. **Stream an answer, and stop one in the middle**, from an app that uses Pumas's `/v1` address. The stopped one should count as unsettled, with its whole reservation charged. The provider's figure should be the same or lower.
5. **Let a budget refuse.** Set the budget to $0.000001 and ask again. Pumas should refuse with `budget_exceeded`, and the provider's usage page should show no new request.
6. **Try what you will use:** a tool call and its result, an image in a prompt, or a model that thinks before it answers.
7. **Compare the sums after a day**, before you raise the budget. If the provider shows more than Pumas, turn the provider off and report it with both figures. Leave out the key.

## What stays charged

Before a request is sent, Pumas reserves the most it can cost. Afterwards:

- The answer says what was used: that is charged.
- The answer broke off, was cancelled, or says nothing usable: the whole reservation stays charged, and the Usage page counts the request as unsettled.
- The provider was not reached, or refused the request: nothing is charged.

**Refusals with 503 or 529 need a look.** Providers send these when they are overloaded and did not take the request, so Pumas gives the reservation back. A proxy on the way can send 503 after the model began, and then the provider may bill what Pumas does not count. The record of such a request keeps the status it was refused with. No page shows it yet. The `sqlite3` command reads it from the ledger, in the `launcher-data/usage` folder of your library root:

```sh
sqlite3 -readonly launcher-data/usage/ledger.db "
  SELECT datetime(started_ms / 1000, 'unixepoch', 'localtime') AS time, provider, model, calls,
         provider_request_id, json_extract(details, '$.refused_with') AS status
  FROM requests WHERE json_extract(details, '$.refused_with') IN (503, 529)"
```

Look for these times, or the provider's request ids, on its usage page. After 35 days the records of a day become totals. These keep the status and the number of requests, but not each one's time and id.
