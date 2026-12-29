//! What a request asks for, and why it may be refused.

use serde::Serialize;

/// Milliseconds on the owner's own clock, which never goes back.
pub type Millis = u64;

/// A request the scheduler knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct RequestId(pub u64);

/// A model on one runtime profile.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct ServingKey {
    pub model: String,
    pub profile: String,
}

impl ServingKey {
    pub fn new(model: impl Into<String>, profile: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            profile: profile.into(),
        }
    }
}

/// Bytes of the two memories a model can be in. `None` is not known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Memory {
    pub gpu: Option<u64>,
    pub system: Option<u64>,
}

/// What a model is expected to add. `None` is not known, or nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    pub gpu: Option<u64>,
    pub system: Option<u64>,
    /// What does not fit in GPU memory can go into system memory.
    pub spills: bool,
}

/// Whose requests take turns with those of others.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Who {
    Owner,
    /// An endpoint key, by its id.
    Key(String),
}

/// Who sent a request, and the name its app gives itself.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Caller {
    pub who: Who,
    pub app: Option<String>,
}

/// What loading a model takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadPlan {
    pub key: ServingKey,
    pub needs: Needs,
    /// Its runtime profile runs one model at a time.
    pub takes_whole_profile: bool,
    /// How long it took the last time.
    pub usual_time: Option<Millis>,
}

/// A request for a local model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub caller: Caller,
    /// How to load the model if it is not loaded.
    pub plan: LoadPlan,
    /// The longest it may wait, when it says so. The owner's limit holds too.
    pub max_wait: Option<Millis>,
    /// When it first arrived, if it waited before.
    pub arrived: Millis,
    /// It came through the network listener, which has fewer places.
    pub from_network: bool,
    /// Somebody else is loading the model already. If that fails, so does this:
    /// a load that failed is not repeated for one who waited for it.
    pub joins: bool,
    /// Nobody knew what became of the last load, but its runtime told that it
    /// still has the model or loads it. This goes on with that.
    pub takes_over: bool,
    /// It named no runtime profile, so the model may run on any.
    pub any_profile: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    QueueFull,
    WaitExpired,
    ModelDoesNotFit,
    LoadFailed,
    LoadOutcomeUnknown,
}

/// Why a request does not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: RefusalCode,
    pub why: Why,
    /// When asking again can help.
    pub retry_after: Option<Millis>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// This many requests wait already.
    NoPlace {
        waiting: usize,
    },
    /// This many requests of the caller wait already.
    NoPlaceForCaller {
        waiting: usize,
    },
    /// It waited this long, while this model was being loaded for so long.
    WaitedTooLong {
        model: String,
        waited: Millis,
        loading: Option<(String, Millis)>,
    },
    TooLittleMemory {
        model: String,
        /// Which memory.
        kind: &'static str,
        needs: u64,
        free: u64,
        keep_free: u64,
    },
    /// Its runtime profile runs one model at a time, and runs another.
    ProfileInUse {
        key: ServingKey,
        by: String,
    },
    /// The runtime's reason.
    LoadFailed {
        model: String,
        reason: String,
    },
    /// A load that somebody else began, and the reason if it left one.
    OtherLoadFailed {
        model: String,
        reason: Option<String>,
    },
    LoadUnknown {
        model: String,
        reason: String,
    },
    /// The outcome of an earlier load is still not known.
    StillUnknown {
        key: ServingKey,
    },
}

impl Why {
    /// The reason in words. A caller is told the name of another model only if
    /// it `sees` it, and what a runtime said as `said` puts it.
    pub fn text(&self, sees: impl Fn(&str) -> bool, said: impl Fn(&str) -> String) -> String {
        let other = |model: &String| match sees(model) {
            true => model.clone(),
            false => "another model".to_owned(),
        };
        match self {
            Self::NoPlace { waiting } => {
                format!("{waiting} requests already wait, which is as many as may")
            }
            Self::NoPlaceForCaller { waiting } => format!(
                "{waiting} requests of this caller already wait, which is as many as one caller may have"
            ),
            Self::WaitedTooLong {
                model,
                waited,
                loading,
            } => {
                let waited = words(*waited);
                match loading {
                    Some((loading, ran)) if loading == model => format!(
                        "waited {waited} for {model}, which has been loading for {} and goes on; ask again to use it",
                        words(*ran)
                    ),
                    Some((loading, _)) => format!(
                        "waited {waited} for {model}, while {} was being loaded",
                        other(loading)
                    ),
                    None => format!("waited {waited} for {model}"),
                }
            }
            Self::TooLittleMemory {
                model,
                kind,
                needs,
                free,
                keep_free,
            } => {
                let kept = match keep_free {
                    0 => String::new(),
                    keep => format!(", of which {} are to stay free", gib(*keep)),
                };
                format!(
                    "{model} needs about {} of {kind} memory, and {} are free{kept}. Memory that other programs use counts as taken",
                    gib(*needs),
                    gib(*free)
                )
            }
            Self::ProfileInUse { key, by } => format!(
                "{} runs on the runtime profile {}, which runs one model at a time and has {} loaded",
                key.model,
                key.profile,
                other(by)
            ),
            Self::LoadFailed { model, reason } => {
                format!("{model} could not be loaded: {}", said(reason))
            }
            Self::OtherLoadFailed { model, reason } => {
                let reason = reason.as_deref().map(|reason| format!(": {}", said(reason)));
                format!(
                    "the load of {model} that this request waited for did not succeed{}",
                    reason.unwrap_or_default()
                )
            }
            Self::LoadUnknown { model, reason } => format!(
                "whether {model} was loaded is not known: {}. Pumas does not try again by itself",
                said(reason)
            ),
            Self::StillUnknown { key } => format!(
                "whether an earlier load of {} succeeded is not known, so it is not loaded again; start it by hand, or stop its runtime profile {} first",
                key.model, key.profile
            ),
        }
    }
}

impl Refusal {
    pub(crate) fn new(code: RefusalCode, why: Why) -> Self {
        Self {
            code,
            why,
            retry_after: None,
        }
    }

    pub(crate) fn retry_after(self, wait: Millis) -> Self {
        Self {
            retry_after: Some(wait),
            ..self
        }
    }
}

/// `bytes` for people, in GiB.
fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30))
}

/// `time` for people.
fn words(time: Millis) -> String {
    let seconds = time.div_ceil(1000);
    match (seconds / 60, seconds % 60) {
        (0, 1) => "1 second".into(),
        (0, seconds) => format!("{seconds} seconds"),
        (1, 0) => "1 minute".into(),
        (minutes, 0) => format!("{minutes} minutes"),
        (minutes, seconds) => format!("{minutes} min {seconds} s"),
    }
}

impl Request {
    /// Whether this serving is of the model it asks for.
    pub(crate) fn is_for(&self, serving: &ServingKey) -> bool {
        let key = &self.plan.key;
        key == serving || (self.any_profile && key.model == serving.model)
    }
}
