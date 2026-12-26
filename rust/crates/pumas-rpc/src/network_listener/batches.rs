//! A list of texts, given to a runtime in parts.
//!
//! A runtime with slots runs every text of an embeddings or rerank request as
//! a request of its own, so one long list would take all of them, the
//! owner's included, until it is done. From the network, a part never has
//! more texts than there are free turns, and turns are given back after it.

use super::admission::{Turn, Turns};
use super::request_rules::BodyRules;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::sync::Arc;

/// The answers of all parts together; what a runtime may answer at once.
const MAX_ANSWER_BYTES: usize = crate::contract::model_operations::MAX_BYTES;

/// A request whose texts can be given to a runtime in parts.
pub(super) struct Batch {
    /// The request without its texts.
    rest: Map<String, Value>,
    texts: Vec<Value>,
    texts_in: &'static str,
    answers_in: &'static str,
    /// Of a rerank request: how many of the best results it wants.
    top_n: Option<usize>,
}

/// Why the parts gave no whole answer.
pub(super) enum Broken {
    /// A part's own answer, which was not a success.
    Answer(Response),
    TooLarge,
    /// An answer that cannot be put together with the others.
    Unreadable,
}

impl Batch {
    /// `body` in parts, when its route has lists and it holds more than one
    /// text.
    pub(super) fn of(rules: BodyRules, body: &Value) -> Option<Self> {
        let (texts_in, answers_in) = match rules {
            BodyRules::Embedding => ("input", "data"),
            BodyRules::Rerank => ("documents", "results"),
            _ => return None,
        };
        let texts = body.get(texts_in)?.as_array()?;
        // A list of numbers is one text, as tokens.
        if texts.len() < 2 || texts.iter().any(Value::is_number) {
            return None;
        }
        let mut rest = body.as_object()?.clone();
        rest.remove(texts_in);
        let top_n = match rules {
            // Each part is asked for all its results, and the best are taken
            // at the end. A `top_n` that is no count is the route's to refuse.
            BodyRules::Rerank => match rest.remove("top_n") {
                Some(top_n) => Some(usize::try_from(top_n.as_u64().filter(|n| *n > 0)?).ok()?),
                None => None,
            },
            _ => None,
        };
        Some(Self {
            rest,
            texts: texts.clone(),
            texts_in,
            answers_in,
            top_n,
        })
    }

    /// Run every part with `run` and put the answers together, as one
    /// request would have been answered.
    pub(super) async fn run<Run, Answer>(
        self,
        turns: &Arc<Turns>,
        first: Turn,
        run: Run,
    ) -> Result<Response, Broken>
    where
        Run: Fn(Bytes) -> Answer,
        Answer: Future<Output = Response>,
    {
        let mut whole: Option<Map<String, Value>> = None;
        let mut answers = Vec::new();
        let mut usage = Map::new();
        let mut bytes = 0;
        let mut done = 0;
        let mut turn = Some(first);
        while done < self.texts.len() {
            let mut held = vec![match turn.take() {
                Some(turn) => turn,
                None => turns.take().await,
            }];
            while held.len() < self.texts.len() - done {
                match turns.try_take() {
                    Some(turn) => held.push(turn),
                    None => break,
                }
            }
            let mut part = self.rest.clone();
            let texts = &self.texts[done..done + held.len()];
            part.insert(self.texts_in.into(), texts.into());
            let part = serde_json::to_vec(&part).map_err(|_| Broken::Unreadable)?;
            let response = run(part.into()).await;
            if response.status() != StatusCode::OK {
                return Err(Broken::Answer(response));
            }
            let read = axum::body::to_bytes(response.into_body(), MAX_ANSWER_BYTES - bytes)
                .await
                .map_err(|_| Broken::TooLarge)?;
            bytes += read.len();
            let mut answer: Map<String, Value> =
                serde_json::from_slice(&read).map_err(|_| Broken::Unreadable)?;
            let Some(Value::Array(mut items)) = answer.remove(self.answers_in) else {
                return Err(Broken::Unreadable);
            };
            for item in &mut items {
                let index = item.get("index").and_then(Value::as_u64);
                item["index"] = json!(index.ok_or(Broken::Unreadable)? + done as u64);
            }
            answers.append(&mut items);
            if let Some(Value::Object(used)) = answer.remove("usage") {
                add(&mut usage, &used);
            }
            whole.get_or_insert(answer);
            done += held.len();
        }
        if self.answers_in == "results" {
            let score = |item: &Value| item["relevance_score"].as_f64().unwrap_or(f64::MIN);
            answers.sort_by(|a, b| score(b).total_cmp(&score(a)));
            answers.truncate(self.top_n.unwrap_or(usize::MAX));
        }
        let mut whole = whole.unwrap_or_default();
        whole.insert(self.answers_in.into(), answers.into());
        if !usage.is_empty() {
            whole.insert("usage".into(), usage.into());
        }
        Ok(Json(whole).into_response())
    }
}

/// Add the counts of one part's `usage` to those before.
fn add(total: &mut Map<String, Value>, used: &Map<String, Value>) {
    for (name, value) in used {
        match (total.get_mut(name), value) {
            (Some(Value::Object(total)), Value::Object(used)) => add(total, used),
            (Some(total), value) => {
                if let (Some(a), Some(b)) = (total.as_u64(), value.as_u64()) {
                    *total = json!(a.saturating_add(b));
                }
            }
            (None, value) => {
                total.insert(name.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    async fn json_of(response: Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
        serde_json::from_slice(&body.unwrap()).unwrap()
    }

    /// Answer `body` as a runtime with four slots does, and note the sizes
    /// of the parts it was given.
    async fn run(rules: BodyRules, body: Value) -> (Value, Vec<usize>) {
        let turns = Arc::new(Turns::default());
        turns.set_capacity(Some(4));
        let parts = Mutex::new(Vec::new());
        let batch = Batch::of(rules, &body).unwrap();
        let first = turns.take().await;
        let answer = batch
            .run(&turns, first, |body| {
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert!(body.get("top_n").is_none());
                assert_eq!(body["model"], "m");
                let list = body.get("input").or(body.get("documents")).unwrap();
                let texts = list.as_array().unwrap().clone();
                parts.lock().unwrap().push(texts.len());
                async move {
                    let items: Vec<_> = texts
                        .iter()
                        .enumerate()
                        .map(|(index, text)| {
                            let size = text.as_str().unwrap().len();
                            json!({"index": index, "embedding": [size], "relevance_score": size})
                        })
                        .collect();
                    let usage = json!({"prompt_tokens": texts.len(),
                        "prompt_tokens_details": {"cached_tokens": 1}});
                    Json(json!({"object": "list", "model": "m", "data": items,
                        "results": items, "usage": usage}))
                    .into_response()
                }
            })
            .await;
        let Ok(answer) = answer else {
            panic!("no answer")
        };
        // Every turn is given back.
        let all: Vec<_> = std::iter::from_fn(|| turns.try_take()).collect();
        assert_eq!(all.len(), 3);
        (json_of(answer).await, parts.into_inner().unwrap())
    }

    #[tokio::test]
    async fn a_list_is_answered_in_order_and_leaves_a_slot_free() {
        let input: Vec<_> = (1..=8).map(|n| "a".repeat(n)).collect();
        let body = json!({"model": "m", "input": input});
        let (answer, parts) = run(BodyRules::Embedding, body).await;
        assert_eq!(parts, [3, 3, 2]);
        let data = answer["data"].as_array().unwrap();
        assert_eq!(data.len(), 8);
        for (n, item) in data.iter().enumerate() {
            assert_eq!(item["index"], n);
            assert_eq!(item["embedding"][0], n + 1);
        }
        assert_eq!(answer["object"], "list");
        assert_eq!(answer["usage"]["prompt_tokens"], 8);
        assert_eq!(
            answer["usage"]["prompt_tokens_details"]["cached_tokens"],
            parts.len()
        );
    }

    #[tokio::test]
    async fn the_best_documents_of_all_parts_are_returned() {
        let documents = ["aa", "a", "aaaa", "aaa", "aaaaa"];
        let body = json!({"model": "m", "query": "q", "documents": documents, "top_n": 2});
        let (answer, _) = run(BodyRules::Rerank, body).await;
        let indexes: Vec<_> = answer["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["index"].as_u64().unwrap())
            .collect();
        assert_eq!(indexes, [4, 2]);
    }

    #[test]
    fn one_text_or_an_odd_request_goes_as_it_is() {
        for (rules, body) in [
            (BodyRules::Embedding, json!({"input": "a"})),
            (BodyRules::Embedding, json!({"input": ["a"]})),
            (BodyRules::Embedding, json!({"input": [1, 2, 3]})),
            (
                BodyRules::Rerank,
                json!({"documents": ["a", "b"], "top_n": 0}),
            ),
            (BodyRules::Chat, json!({"input": ["a", "b"]})),
        ] {
            assert!(Batch::of(rules, &body).is_none(), "{body}");
        }
        assert!(Batch::of(BodyRules::Embedding, &json!({"input": [[1], [2]]})).is_some());
    }
}
