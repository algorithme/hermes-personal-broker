# PR #1 review fixes + Renovate for hermes-personal-broker

## Context

PR #1 (`feat/mail-broker-mvp` → `main`, CI green at `970c453`) has two inline Copilot review comments. Each was graded with the user:

| # | Where | Claim | Validity | Urgency | User decision |
|---|---|---|---|---|---|
| 1 | `src/config.rs:89-93` | Token files with a leading space, an internal newline or non-ASCII characters pass startup, but no client can ever authenticate with them | 9/10 (an *inner* space does work today) | 3/10 (fails closed) | **Fix now** |
| 2 | `src/imap.rs:77-79` | A flags-only FETCH that carries a requested UID gets recorded first, and the dedup then drops the full response (blank from/subject/date, `has_attachments: false`) | 7/10 (async-imap 0.12.0 passes every FETCH to the caller; needs a concurrent flag change plus a server that adds the UID) | 3/10 (wrong data shown to the agent, no security impact) | **Fix now, integration test only** |

The user also wants Renovate added through `/update-manager:renovate-sync`, plus a write-up of the gaps in renovate-sync this repo exposes, so they can extend the skill. Outcome: both fixes on PR #1's branch with every CI check passing; a separate stacked branch with a validated Renovate setup; and an untracked follow-up doc in the plugin's source repo.

## 1. Non-negotiables

**Affected area.**
- `config.rs`: `Config::from_lookup` reads the token via `read_secret`, which trims trailing whitespace only, and then checks length ≥ 32.
- `http.rs`: `token_matches` takes the text after the first space of `Authorization`, trims it, and compares it to the token in constant time. `HeaderValue::to_str` accepts only visible ASCII plus space and tab, and headers can't carry newlines.
- `imap.rs`: `search` runs EXAMINE, then `uid_search` (sorted newest first, deduplicated, truncated to `limit`), then one `UID FETCH`. It keeps the first `Fetch` per UID, builds `message::summary`, and finally re-sorts.

**Constraints, and how the plan honors each:**
- **ADR-0001, read-only.** The FETCH fix only changes which response gets *used*. It adds no IMAP command, and the `clippy.toml` guard is unchanged.
- **No secrets or mail in logs or errors.** The token error names `BROKER_TOKEN_FILE` and never echoes the content, and the test asserts this.
- **ADR-0002, bearer token.** Same mechanism with a stricter input check, so the ADR's wording still holds.
- **Public repo, hardened CI.**
  - Renovate `gitAuthor` is `olivier morel <algorithme@users.noreply.github.com>`, the convention in the user's other repos, never the private git email.
  - The Renovate workflow must pass this repo's CI gates (actionlint, zizmor 1.33.1, typos), so it follows `ci.yml` instead of the plugin template:
    - top-level and job-level `permissions: {}`
    - SHA-pinned `renovatebot/github-action` with an exact-tag comment, `# vX.Y.Z`
    - `timeout-minutes`
    - **no `actions/checkout` and no `configurationFile`** (Renovate reads `renovate.json5` from the repo itself, as in airc), so the job token gets no access at all
- **Starting state:** `feat/mail-broker-mvp` at `970c453`, clean tree. The only `shortcut:` marker is `src/imap.rs:130` (whole-message download). It's unrelated and unchanged.

**Success criteria:**
1. A token file with a leading space, an inner space, an internal newline, a BOM or any non-ASCII character stops startup with an error that starts with `BROKER_TOKEN_FILE:` and doesn't contain the token. A trailing newline and tokens from `openssl rand -hex 32` / `-base64 32` are still accepted.
2. `search` builds each summary from the most complete response for that UID (header first, then BODYSTRUCTURE). The Dovecot integration test passes unchanged (subject, from, unread, `has_attachments`).
3. On `feat/mail-broker-mvp`, the CI checks pass locally (fmt, clippy `-D warnings` with no "does not refer to" warning, tests including the Dovecot test), and CI on PR #1 is green after the push.
4. On `deps/renovate-sync-2026-12-13`, stacked on PR #1, the following all hold:
   - `renovate-config-validator --strict --no-global` passes.
   - `renovate --platform=local --dry-run=extract` lists the cargo deps, `rust` from both `Dockerfile` and `rust-toolchain.toml`, `dovecot/dovecot`, `rhysd/actionlint`, cargo-deny, zizmor and the pinned actions.
   - actionlint, online zizmor 1.33.1 and typos pass.
   - That PR's CI is green.

## 2. Decisions

All settled with the user:
- Token fix **now**.
- FETCH fix **now**, with **no new test**.
- Minor-update automerge: **none** (`automerge_minor: false` everywhere).
- Landing: **fixes on PR #1; Renovate on stacked branch `deps/renovate-sync-2026-12-13`**, with a PR whose base is `feat/mail-broker-mvp`. GitHub moves the base to `main` when PR #1 merges and its branch is deleted. If PR #1 is squash-merged, rebase with `git rebase --onto main`.
- **Rust toolchain: one grouped PR, approval-only.** Enable the `rust-toolchain` manager. A `manual-only` entry `rust` in the inventory makes the generator emit `dependencyDashboardApproval: true`. A user-managed rule groups both `rust` deps (`matchDatasources: ['docker','rust-version']`, `groupName: 'rust toolchain'`), so one PR bumps both files, created only when ticked on the dashboard.
- **Release age:** a user-managed rule with `matchManagers: ['cargo']`, the automerged tiers (`patch`, `pin`, `digest`, `lockFileMaintenance`) and `minimumReleaseAge: '3 days'`. Security PRs aren't delayed.
- **Vulnerability source: Dependabot alerts.** There's no config key for it. The user enables Dependabot alerts in repo settings, and the token gets "Dependabot alerts: Read". Weekly cargo-deny in CI stays as the backstop.
- **Follow-up doc: yes.**

Taken from existing conventions: the noreply `gitAuthor`, the hardened workflow, `helpers:pinGitHubActionDigests` (the actions are already SHA-pinned), and `dependencyDashboard: { enabled: true }` (aws-infrastructure's form; the template's boolean fails `--strict`).

## 3. Models

- **`Config.token: Secret`** (rule changed): at least 32 bytes, **every byte printable ASCII `0x21`–`0x7E`**. That means no whitespace, control characters, BOM or non-ASCII. Rationale: whitespace and non-ASCII can't reach `token_matches` intact. `read_secret` is unchanged. The IMAP password keeps its current rules (Gmail app passwords may contain spaces).
- **`async_imap::types::Fetch`** (reused): a requested UID can get more than one FETCH response, for example an unsolicited flags-only update plus the full response. Rule: use the response with `header()`, then the one with `bodystructure()`. Ties go to the last one. A UID with no response is skipped, and one with only a partial response still appears (no worse than today). `total` is unchanged, because it's counted before truncation.
- **`MessageSummary` / `SearchOutput`**: unchanged.
- **`inventory.md`** (new, written by `/update-manager refresh`, then curated):
  - `rust` (Cargo.toml/Cargo.lock)
  - `dockerfile` (`Dockerfile`), with `manual-only: rust`: "moves with rust-toolchain.toml; approve the grouped PR on the dashboard"
  - `docker-compose` (`tests/imap/compose.yaml`, test-only Dovecot)
  - `github-actions` (`.github/`, SHA-pinned)

  All four have `automerge_minor: false`. `update-manager.constraints.yml`: none, not created.
- **`renovate.json5`**, generated, plus **hand-added top-level keys** that a re-sync would drop until the skill learns them. Each is commented `// hand-added, see renovate-sync follow-up`:
  - `'rust-toolchain'` in `enabledManagers`
  - `ignorePaths: []` (`config:recommended` ignores `**/tests/**`, which would hide Dovecot)
- **Cross-manager group** (concept, for the follow-up doc): one dependency name seen by two managers (`rust` via `dockerfile` and `rust-toolchain`) that must move in one PR.

## 4. Functions

- **`Config::from_lookup`** (`src/config.rs`), changed: one check replaces the length check. If `token.len() < 32 || !token.bytes().all(|b| b.is_ascii_graphic())`, return `BROKER_TOKEN_FILE: the token must be at least 32 printable ASCII characters, without spaces`.
- **`imap::search`** (`src/imap.rs`), changed:
  - For each UID in `uids`, which is already newest first, select `fetches.iter().filter(|f| f.uid == Some(uid)).max_by_key(|f| (f.header().is_some(), f.bodystructure().is_some()))`. Skip the UID if nothing matched, and build the summary as today.
  - This removes the `found.iter().any(..)` dedup and the final `sort_by_key`, so `found` becomes `Vec<MessageSummary>`.
  - A comment explains why the most complete response wins.
- **`http::token_matches`**: unchanged.
- **Renovate:**
  - `/update-manager refresh`, then curate `inventory.md` as in §3.
  - `/renovate-sync init`.
  - Hand edits:
    - the two top-level keys
    - `dependencyDashboard` object form
    - the hardened workflow
    - the two user-managed rules (rust group and cargo release age)
    - the Dockerfile comment "the image already has 1.100.0", reworded so it stays true after bumps

## 5. Diagram

```
search(): one UID FETCH; an unsolicited response can name a requested UID

  * 12 FETCH (UID 345 FLAGS (\Seen))                              <- unsolicited, partial
  * 12 FETCH (UID 345 FLAGS .. BODYSTRUCTURE .. BODY[HEADER.FIELDS ..])
  * 11 FETCH (UID 340 ...)
  a5 OK
      today : first response per UID wins             -> UID 345 summary is blank
      fixed : for uid in uids (newest first):
                max_by_key(has header, has bodystructure) -> UID 345 summary is full

Renovate: rust toolchain
  Dockerfile  rust:1.100.0-alpine  --(dockerfile mgr, docker ds)-------\
                                                                        +-> group "rust toolchain"
  rust-toolchain.toml channel 1.100.0 --(rust-toolchain mgr, rust-version ds)-/      |
                                                     dashboard approval (manual-only) v
                                                             one PR bumping both files

Branches
  main ── feat/mail-broker-mvp (PR #1) ── fix: token ── fix: fetch ── plan doc
                                                                         \
                                                deps/renovate-sync-2026-12-13 (PR → feat/mail-broker-mvp)
```

## 6. File tree

```
--- feat/mail-broker-mvp (PR #1) ---
src/config.rs                     # token: ≥32 printable ASCII, no spaces; +1 unit test
src/imap.rs                       # search: most complete FETCH per UID; drop dedup + re-sort
README.md                         # BROKER_TOKEN_FILE row wording
docs/plans/pr-1-review-fixes-and-renovate.md   # this approved plan
--- deps/renovate-sync-2026-12-13 ---
inventory.md                      # new: 4 subprojects, automerge_minor false, manual-only rust
renovate.json5                    # new: generated + rust-toolchain mgr, ignorePaths [], 2 user-managed rules
.github/workflows/renovate.yml    # new: SHA-pinned action, permissions {}, no checkout
Dockerfile                        # comment no longer cites 1.100.0
--- outside this repo, untracked, not committed ---
~/projects/ai-tools-marketplace/docs/follow-ups/renovate-sync-gaps.md   # skill gaps, worked example, acceptance scenarios
```

## 7. Tests

- **Token, new unit test** `token_must_be_printable_ascii_without_spaces` in `config.rs`. Inputs: `" "+TOKEN`, a newline in the middle, a space in the middle, `"\u{feff}"+TOKEN`, `TOKEN+"é"`. Each must fail with an error that starts with `BROKER_TOKEN_FILE:` and doesn't contain the token. The existing `defaults_and_trimmed_secrets` (trailing newline accepted) and short-token tests keep passing.
- **FETCH:** no new test (user decision). The Dovecot integration test guards the normal path. Residual risk: the duplicate-response branch has no test, because async-imap's `Fetch::new` is `pub(crate)` and the race can't be forced. It's covered by review.
- **Rust checks, run as CI runs them:**
  - `cargo fmt --check`
  - `cargo clippy --all-targets --locked -- -D warnings`, with the clippy log grepped for "does not refer to"
  - `docker compose -f tests/imap/compose.yaml up -d && cargo test --locked -- --include-ignored`
  - cargo-deny isn't installed locally. The dependencies don't change, and CI's `deny` job covers it.
- **Renovate**, with the validator pinned to the Renovate major the chosen action release runs:
  - `npx --yes --package renovate@<major> -- renovate-config-validator --strict --no-global renovate.json5`
  - `renovate --platform=local --dry-run=extract`: check the dependency list in criterion 4. This catches silent misses like the `tests/` ignore.
  - `actionlint`
  - `GH_TOKEN=$(gh auth token) uvx zizmor@1.33.1 .github/workflows/`, so the online audits run as they do in CI
  - `uvx typos`
- **After push:** CI green on PR #1 and on the Renovate PR.
- **Completion review:** one `ponytail-review` of the cumulative change (both fix commits, the plan doc, the Renovate commit).
- **Not testable before merge:** the first real Renovate run. It needs `RENOVATE_TOKEN` and runs from `main` via `workflow_dispatch`.

## 8. Size check

- **Fixes:** about 40 changed lines (config about 25 with the test, imap about 15 net, README 1), plus the plan doc.
- **Renovate:** about 300 new lines.
- **Follow-up doc:** about 100 lines, in another repo and not committed.

Well under 2000, so no split is needed beyond the two branches the user chose.

## 9. ADR check

None needed.
- The token rule tightens input validation under ADR-0002 without changing it.
- The FETCH change is a bug fix.
- Renovate is the user's standard across repos, and the reason for each rule lives in its `description`.

## 10. Documentation check

- `README.md`: `BROKER_TOKEN_FILE` row, "at least 32 printable ASCII characters, no spaces".
- `Dockerfile`: comment no longer cites the version.
- PR #1 description: one line per fix.
- Renovate PR body:
  - `RENOVATE_TOKEN` fine-grained PAT permissions: Contents R/W, Pull requests R/W, Issues R/W, Workflows R/W, **Commit statuses R/W** (the 3-day status check), **Dependabot alerts R**
  - enable Dependabot alerts in repo settings
  - run `workflow_dispatch` after merge
  - the hand-added keys that a re-sync would drop
- `ai-tools-marketplace/docs/follow-ups/renovate-sync-gaps.md`, in that repo's follow-up format (status, problem, delivery checklist):
  1. `rust-toolchain` ecosystem/manager mapping
  2. cross-manager grouping from inventory
  3. a preserved region for top-level keys (`ignorePaths`, extra managers)
  4. `ignorePaths` for test-only manifests under `config:recommended`
  5. a workflow template that passes zizmor (SHA pin, `permissions: {}`, no checkout/`configurationFile`)
  6. noreply `gitAuthor` for public repos
  7. `dependencyDashboard` object form and `matchPackagePatterns` migration, so `--strict` passes
  8. token scopes: Commit statuses write with `minimumReleaseAge`, Dependabot alerts read
  9. a `--dry-run=extract` check

  It uses this repo as the worked example.
- `.contexts/index.md`: unchanged.

## Execution order

1. On `feat/mail-broker-mvp`, one commit each: the token fix (with its test and the README line), the FETCH fix, and the plan doc. Then run the Rust checks.
2. `git switch -c deps/renovate-sync-2026-12-13`; `/update-manager refresh` → curate inventory; `/renovate-sync init` → hand edits (§4); validate (§7); commit.
3. Write the follow-up doc in `ai-tools-marketplace` (untracked).
4. Completion review; push both branches; open the Renovate PR against `feat/mail-broker-mvp`; update the PR #1 description; confirm CI on both. The Copilot threads get no replies unless the user asks.
