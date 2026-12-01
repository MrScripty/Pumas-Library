# Issues, limitations and dispositions

Authority: [plan](plan.md). These are development/acceptance facts, not permission
requests. No issue currently blocks writing or selecting this plan.

| ID | Fact / risk | Disposition and owner | Closure / re-plan condition |
| --- | --- | --- | --- |
| I1 | Historical attempts lack immutable upstream revision and actual completion receipt. | Core resolution explicitly accepts selected local files, preserves Error, creates no HF receipt. Product/UI explain this distinction. | C2/C7 prove honest disposition; require a different plan if historical upstream verification becomes mandatory. |
| I2 | Current guards have focused evidence, but not the complete downloader/watcher/reclassification flow. | M2 exercises actual composed owners and bounded siblings. | C1/C4 and every consumer disposition satisfied; no claim that the old guard tests already close it. |
| I3 | HF partition version is currently reconstructed as 5 inside shared envelope 7. | M1 introduces a separately scoped HF format discriminator and real old-reader/generic-writer round trips before expanding the path. | C5; revise representation if preserved opaque partition or old-reader rejection cannot be established. |
| I4 | Candidate evidence can be ambiguous, stale or incomplete. | Core requires exact selected artifact evidence and explicit selection, rechecks under physical authority, returns typed outcomes. | C3/C4; do not silently bind by family/basename/size. |
| I5 | Uncertain publication or interrupted operation may leave apparent success without durable acknowledgement. | Existing publisher/owner retains exclusion; exact operation is reconciled against one durable resolution/release pair. | C6; no automatic replay after unknown transport outcome. |
| I6 | Native desktop/package and other supported-platform evidence have not run for new behavior. | Implementer qualifies environments and runs declared procedures; required unavailable evidence stays blocked. | C1/C7/C9/C10. A headless mock or disabled sandbox is insufficient for normal desktop acceptance. |
| I7 | Original checkout contains unrelated tracked acquisition edits and an unrelated untracked document. | Keep planning docs separate; implementation uses governed latest-main checkout with clean declared source. | Verify preservation at admission and closure; never absorb edits merely because a planned path overlaps them. |
| I8 | Previously failed root claims may lack verified recovery proof. | Preserve existing conservative startup handling; exact automatic takeover is outside this plan. | No weakening of claim validation. New need for claim recovery reopens scope and its own proof contract. |
| I9 | Model files can total terabytes. | Metadata/stat-only recovery, tiny authored fixtures, repo `.venv`; no model copying or backup and no payload hash/scan. | C8 and runtime/user documentation; any payload IO requirement reopens D6 before implementation. |
| I10 | First reconciliation deliberately prevents older direct HF readers from reading the upgraded library. Lanternwake/Eidetic pins have not yet been obtained; their source directories are not present beside this checkout. | M1 owner identifies exact dependency revisions and tests real direct consumers separately from existing clients of the upgraded RPC server. UI warns before confirmation. | C5 blocks UI expansion until exact consumer evidence exists; C7 requires warning/cancel evidence. Do not infer compatibility from an upgraded server. |
| I11 | Startup-restored failures retain dormant `DestinationExecutionOwner` claims; the current generation-scoped release cannot settle a claim with no runnable generation. | M1 extends that existing owner with exact verified dormant settlement after durable release, retaining stale-inventory fencing and unrelated paused claims. | C2/C4/C6: same-process same-destination transfer, stale replay/generation race, paused preservation and interruption between publication/settlement. No queue-wide reset. |
| I12 | PR #69's audio qualification fails before confinement; selected runtime metadata is missing from its failure artifact. | Review follow-up preserves installed selection in CI; the candidate owner must compare the failing selection with the source recipe and rerun qualification. | C9 remains unsatisfied until the actual candidate passes. A resolver-only comparison cannot attest retained installed bytes, confinement or inference. **Obsolete (2026-12-01):** `7ded028e` removed the audio candidate recipe and moved audio onto the Torch sidecar, so this item no longer applies to C9. |

Record new findings with the responsible owner, affected claim/slice, precise
blocking condition and concrete next action. Resolve contradictory authority at
its owner. Do not hide a required finding as an advisory note or accept it merely
because unrelated tests pass.

## Implementation dispositions, 2026-10-12

I3/I10: HF-6 discriminator and exact pinned-reader tests passed before UI expansion;
see M1 evidence. I11: exact dormant settlement, immediate transfer and stale fences
are implemented and tested; its interruption proof remains in C6. I12: audio cold
and warm installs reproduced all 68 artifact identities and passed confinement as
recorded in `docs/investigations/pr69-audio-ci-followup-2026-10-10.md`; the user's
checksum policy supersedes automatic installed-byte checks. Inference is untested.
I2 and the remaining C3/C4/C6/C8 composed evidence remain open. Required native
macOS/Windows results require the maintainer's push; no new result is claimed here.
