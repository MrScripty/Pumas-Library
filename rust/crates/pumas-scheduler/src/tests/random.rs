//! Random work on a small computer, for several seeds: everybody gets on.

use super::*;

/// When the last request comes.
const ENDS: Millis = 10 * MINUTE;

/// Repeats itself for the same seed (xorshift).
struct Dice(u64);

impl Dice {
    fn below(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % sides
    }
}

/// How the work differs.
#[derive(Clone, Copy, Debug, Default)]
struct Work {
    priorities: bool,
    /// Models that share a profile, can lie partly in RAM, or lie there only.
    mixed: bool,
    leases: bool,
    /// Requests come fast, and answers take long.
    busy: bool,
}

/// A request that runs, and until when.
struct Runs {
    id: RequestId,
    until: Millis,
    key: ServingKey,
}

fn everybody_gets_on(work: Work, seed: u64) {
    let told = format!("{work:?}, seed {seed}");
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let count = 3 + dice.below(4);
    let models: Vec<_> = (0..count)
        .map(|i| {
            let mut one = model(&format!("m{i}"), 3 + dice.below(20));
            one.load_time = (3 + dice.below(25)) * SECOND;
            match dice.below(6) {
                0 if work.mixed => one = one.on_profile("shared"),
                1 if work.mixed => one.plan.needs.spills = true,
                2 if work.mixed => one = in_ram(&format!("m{i}"), 2),
                _ => {}
            }
            one
        })
        .collect();
    let settings = Settings {
        places: 10_000,
        places_of_owner: 10_000,
        places_per_caller: 10_000,
        max_wait: 30 * MINUTE,
        may_go_ahead: dice.below(10) as u32,
        ..settings()
    };
    let mut pc = Computer::with(settings, 24, &models);
    pc.system = Some(64 * GIB);
    let (pause, longest) = if work.busy { (8, 40) } else { (32, 16) };
    let mut waiting: Vec<RequestId> = Vec::new();
    let mut running: Vec<Runs> = Vec::new();
    let mut next = 0;
    while pc.now < HOUR {
        let now = pc.now;
        for over in running.extract_if(.., |runs| runs.until <= now) {
            pc.leave(over.id);
        }
        let lasts = |dice: &mut Dice| (1 + dice.below(longest)) * SECOND / 4;
        if next <= now && now < ENDS {
            next = now + dice.below(pause) * SECOND / 4;
            // The first ones are asked for most.
            let which = dice.below(count).min(dice.below(count)) as usize;
            let key = models[which].plan.key.clone();
            let caller = match dice.below(4) {
                0 => owner(),
                n => self::key(&format!("key {n}")),
            };
            let priority = match dice.below(10) {
                0 if work.priorities => Priority::Interactive,
                1 | 2 if work.priorities => Priority::Background,
                _ => Priority::Normal,
            };
            let is_loaded = pc.loaded.contains_key(&key);
            let runs = is_loaded
                .then(|| pc.scheduler.run(now, &key, Some(&caller), priority))
                .flatten();
            match runs {
                Some(id) => running.push(Runs {
                    id,
                    until: now + lasts(&mut dice),
                    key: key.clone(),
                }),
                None => waiting.push(pc.ask_as(caller, &key.model, priority)),
            }
            if work.leases && is_loaded && dice.below(30) == 0 {
                let time = Some((5 + dice.below(60)) * SECOND);
                let _ = pc.scheduler.lease(now, owner(), key, time, true);
            }
            pc.drive();
        }
        let gone = pc.unloads.len();
        pc.pass(SECOND / 4);
        for name in &pc.unloads[gone..] {
            let used = |runs: &Runs| runs.key.model == *name && runs.until > pc.now;
            assert!(!running.iter().any(used), "{name} was in use: {told}");
        }
        for id in waiting.extract_if(.., |id| pc.ended.contains_key(id)) {
            // One that was refused fails here.
            let since = pc.ran_at(id);
            let key = pc.scheduler.running[&id].key.clone();
            running.push(Runs {
                id,
                until: since.max(pc.now) + lasts(&mut dice),
                key,
            });
        }
        if now > ENDS && waiting.is_empty() && running.is_empty() {
            return;
        }
    }
    panic!("{} still wait: {told}", waiting.len());
}

#[test]
fn random_work_is_all_done() {
    let all = [false, true];
    for (priorities, mixed) in all
        .into_iter()
        .flat_map(|one| all.map(|other| (one, other)))
    {
        for (leases, busy) in all
            .into_iter()
            .flat_map(|one| all.map(|other| (one, other)))
        {
            let work = Work {
                priorities,
                mixed,
                leases,
                busy,
            };
            for seed in 1..=2 {
                everybody_gets_on(work, seed);
            }
        }
    }
}
