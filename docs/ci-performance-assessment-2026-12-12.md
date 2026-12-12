# CI/CD performance assessment: getting pipelines under 10 minutes

Date: 2026-12-12. Repo: `soulaudio/player`. Prices verified against live sources on this date; GitHub cut hosted-runner prices ~39% on 2026-01-01, so older write-ups quote stale numbers. Billing figures below are derived from per-job runner-minutes because the authoritative org billing API needs `admin:org` scope (check the GitHub billing UI for exact spend).

## TL;DR

Two root causes explain almost all the slowness and almost all the cost:

1. **macOS on GitHub-hosted runners.** It bills at a 10x multiplier (so ~76-80% of every PR run's cost despite ~31% of the compute), it runs on a weak 3-core M1, and its free-tier queue is non-deterministic (one PR run sat 26 minutes in queue). GitHub and Apple are both retiring Intel macOS, so the 25-49 minute Intel build has no future.
2. **Rust compiles that are either duplicated, uncached, or emulated.** The daily PR gate compiles the app twice per leg (debug + release). The server image compiles arm64 under QEMU (a ~15-25x penalty) when the same binary builds natively in ~2 minutes in the adjacent job.

The honest verdict on "everything under 10 minutes":

| Pipeline | Today | Under 10 min achievable? |
|---|---|---|
| CI - Main (PR gate) | 12 min median, 35 min tail | **Yes** (free-config restructuring; paid/main-only macOS makes it deterministic) |
| CD - Server release | ~55 min (one pass) | **Yes** (native arm64 build or Depot) |
| CD - Flathub | ~10 min | Borderline; low value (off release path, intentional from-source build) |
| CD - Server image (CI) | ~5 min | Already fine |
| CD - Site | 16-32 s, failing | Not a speed issue (404 precondition bug) |
| Quality / Security / lockfile / PR-title / etc. | < 1 min | Already fine |
| **CD - Release (desktop)** | ~84 min clean pass (173 min with retries) | **No, not fully.** Realistic floor ~25-40 min even with money, because the macOS build -> universal -> e2e chain plus the signed publish/verify ladder cannot be parallelized away without dropping shipped platforms or skipping e2e on the exact bytes we ship. |

Net: we can put the PR gate and the server release under 10 minutes, and roughly halve the desktop release, at **near cost parity** (recommended third-party mix is ~$100-120/mo, dropping to ~$60-80/mo if we drop Intel macOS, versus ~$156-174/mo today on GitHub standard). GitHub's own larger runners cost *more* (~$233/mo) and still miss the goal.

---

## Current state, measured

### The cost unit: one CI - Main run

Measured from run `48896030044` (per-job runner-minutes x OS multiplier):

| Job | Runner | Compute (min) | Billed (min, 10x macOS / 2x Win) |
|---|---|---|---|
| rune (native UI head) macos | macos-latest | 9.7 | 100 |
| rust (service + host) macos | macos-latest | 3.8 | 40 |
| rune (native UI head) ubuntu | ubuntu-latest | 8.3 | 9 |
| rust (service + host) ubuntu | ubuntu-latest | 9.1 | 10 |
| rust (service + host) windows | windows-latest | 4.4 | 10 |
| rune (Wayland) | ubuntu-latest | 5.2 | 6 |
| rune (Windows build) | windows-latest | 2.1 | 6 |
| others (admin UI, prose, banner, gate) | ubuntu-latest | ~0.6 | ~3 |
| **Total** | | **~43** | **~185** |

The two macOS jobs are ~140 of ~185 billed minutes: **~76% of the cost of every PR**, for ~31% of the compute. At GitHub's current macOS base rate ($0.062/min), one CI - Main run costs roughly **$1.05, of which ~$0.84 (80%) is macOS**. All jobs are on standard runners today (no larger or custom runners in use), so there is headroom in every direction.

### Run-volume note

Activity is extremely bursty: a 300-run sample spanned only 1.2 days (the Dec 10-11 release crunch). CI - Main is the most frequent heavy workflow (dozens of runs/day during active work); CD - Release ran 9 times in the recent window (mostly retries around one release).

---

## CI - Main (the daily PR gate): 12 min median, 35 min tail

Wall-clock is set by a single job on every run: `rune (native UI head)`. Everything else finishes 4-6 minutes in; `ci-success` just waits on that job.

**Where the time goes (warm-cache norm):**
- Each rune leg compiles the app **twice**: a debug build for `Test (headless)` plus a second **release** build (the Linux `Perf suite` ~258 s, the macOS `Now Playing e2e` ~363 s). The second release compile is the dominant blocking cost.
- The macOS `Now Playing e2e` is `continue-on-error: true` (it gates nothing today) yet adds ~6 minutes to the macOS critical leg and extra macOS-runner demand.
- `rune (Wayland)` is a third independent Linux app build (separate cache key, no `shared-key`), ~242 s of pure duplication (not on the critical path today).

**The 12-vs-35 minute variance is pure macOS queue, not compile or cache.** In the 34m54s outlier, `rune (macos)` sat **26 minutes in queue** then built in a normal ~9 minutes. Cache restores are a steady 33-57 s across the sample; warm is the norm.

**Floor:** free-config restructuring (split the perf build into its own parallel job, move the non-blocking macOS e2e off PRs, give the Linux rune jobs a shared cache key) floors a warm run at **~6-7 min**. Pairing that with macOS-on-main-only makes `< 10 min` **deterministic**. Larger paid Linux runners take compile jobs to ~3-4 min.

**Hard limit:** `soul-player-rune` (wgpu + winit + Rune + core git dep) is large, and `Swatinem/rust-cache` prunes local-crate artifacts (they change every PR), so one debug compile + link is ~90-190 s even warm, plus ~90-110 s per-job overhead. Any job that builds the app has a ~4-5 min floor on standard runners; a release build is a distinct second compile.

---

## CD - Release (desktop): ~84 min clean pass, 173 min with retries

The "173 min" in the record is three stacked attempts, not one pass. A clean single pass is ~84 min: ~48 min critical-path compute plus **~36 min of pure macOS Apple-silicon runner queue**, acquired serially at four separate stages (`macos-universal` +5 min, `e2e(aarch64)` +10 min, `install-candidate(arm64)` +16 min, `install-script(arm64)` +5 min).

**Worst single job: the macOS Intel (`macos-15-intel`) build, 25-49 min.** It runs cold every release (its `x86_64-apple-darwin` cache key is evicted under the 10 GB repo cache cap) on slow Intel silicon. Sub-costs: `cargo install cargo-packager` from source (~5 min) and the full release binary build (~18 min warm, ~34 min when the Intel runner is slow). `macos-universal` is also **missing the `Swatinem/rust-cache`** that every other build leg has, so it recompiles cargo-packager too.

**Retry/gate structure:**
- `guard` is normally 17 s but polls main's "CI success" check for up to 30 min; a transient flake (the known i18n locale race on the rune legs) cost a 15-minute guard failure plus a re-tag in run `48825940646`.
- The `environment: release` gate has **no protection rules configured** (zero wait today); it is a latent knob.
- rollback / rollback-drill / homebrew-drill jobs were all skipped in the real release (0 cost).

**Floor:** free-config only (binstall cargo-packager, add rust-cache to `macos-universal`, warm the Intel cache) lands ~65-70 min, because config cannot touch the ~36 min macOS queue. Adding structural + paid levers (drop Intel, kill the redundant per-arch install legs, paid/self-hosted macOS to remove the queue) lands **~25-35 min**. The macOS build -> universal -> e2e chain (~16-20 min irreducible) plus the sequential signed publish/verify/site/install-script ladder means **< 10 min is not realistic for the full multi-platform release** without dropping platforms or skipping e2e on the shipped bytes. This workflow runs rarely, so the target should be "fast and reliable (~25-35 min, no retries)", not "< 10 min".

---

## CD - Server release: ~55 min, all QEMU

The `image` job's "Build and push multi-arch image" step ran **54m43s**, essentially 100% arm64 Rust compiled under QEMU emulation (the amd64 half was a 9 s cache hit). The **same** `cargo build --release -p soul-audio-server` compiles natively in **~2 min on `ubuntu-22.04-arm`** in the same workflow's `binaries` job: a ~15-25x emulation penalty. `CD - Server image` (CI) is only ~5 min because it builds **amd64-only, no QEMU**, which is the entire 5-vs-55 delta.

The Dockerfile (`crates/soul-audio-server/Dockerfile`) is a naive 3-stage build with `COPY . .` *before* `cargo build`, so any source change busts the layer cache and forces a full dependency recompile. The `perf/server-dockerfile-cargo-chef` branch tried to fix this but its CI failed: `cargo chef cook` panicked reconstructing the `crates/alloc-probe` path member (`recipe.rs:224`), so it never merged. The "118 min" run was 3 attempts (the image built twice; attempt 1 built the full image in 52 min then failed on an 8-second sigstore attestation 500).

**Floor:**
- **Native per-arch build** (amd64 on `ubuntu-22.04`, arm64 on `ubuntu-22.04-arm`, push by digest, merge with `buildx imagetools create`): **~6-8 min**, zero extra cost, infra already proven in-repo.
- **Depot Build** (`depot/build-push-action`, native amd64+arm64 in one build, auto layer cache): **~3-5 min** at $0.04/min (~$8/mo at current volume).
- cargo-chef only helps as a layer cache *on top of* native runners; as a QEMU band-aid it is fragile (cold or any Cargo.lock bump still ~50 min).

---

## Other pipelines

- **CD - Flathub (~10 min):** "Build from source, offline" is ~7m42s (a ~740-crate release compile inside flatpak-builder). Intentional and off the release critical path (PR/weekly). An 8-vCPU runner would shave ~3 min; low value.
- **CD - Site (16-32 s, failing):** not slow, broken. `website/scripts/fetch-release.mjs` 404s resolving the "latest" desktop release because no desktop `v*` release exists yet (only `soul-audio-server-v0.1.0`, deliberately `--latest=false`). Fix: make the script tolerate "no release yet", or stop deploying the site on `main` pushes until the first desktop release ships.
- **CD - Server image (CI, ~5 min):** fine; the ~4m44s amd64 compile is cacheable with cargo-chef/sccache if we want ~2-3 min.
- **Everything sub-minute** (Quality, Security, Actions lockfile, Server infra, PR title, Infrastructure): healthy, no action.

---

## Runner options and cost

GitHub standard is the baseline. GitHub's own larger runners cost more and do not fix QEMU or give a persistent Rust cache. The two dead providers (BuildJet shut down 2026-03-31; Cirrus Runners closed to new customers April 2026) are excluded.

| Provider | Linux x86_64 $/min | Native arm64? | macOS? price | Docker multi-arch | Rust cache | Free tier | Setup |
|---|---|---|---|---|---|---|---|
| GitHub standard | 2c $0.006 / 4c $0.012 / 8c $0.022 | Yes; `ubuntu-24.04-arm` free | 3c M1 $0.062; M2 Pro $0.102 | QEMU only | stock cache, 10GB/repo | std allowance | native |
| **Blacksmith** | 2c $0.004 / 4c $0.008 / 8c $0.016 | **Yes, cheapest 2c $0.0025** | **M4 $0.08 flat** | native arm, matrix+manifest (single-job "soon") | **Best: sticky disks, 3.6s vs 164s Rust rebuild** | **3,000 min/mo, no card** | label swap |
| **Depot (runners)** | 2c $0.006 / 4c $0.012 / 8c $0.024 | Yes (same price) | M2/M4 $0.08 flat | n/a (see Depot Build) | blob accel only on runner | none; $20/mo plan | label swap |
| **Depot Build** (Docker) | 16-vCPU builder **$0.04/min** | **Yes, native amd64+arm64 in one build** | n/a | **Best: drop-in action, 50GB persistent cache** | n/a | 500 min on $20 plan | one-line action swap |
| WarpBuild | 4c $0.008 / 8c $0.016 | **Yes, cheapest 4c $0.006** | M4/M5 Pro 6c $0.08 | **Docker Builders: native, from $0.06/min** | Warp Drive volumes | undisclosed | app + label; needs a GitHub Org |
| Namespace | 4c $0.004-0.006 | early access, pricey ($0.028) | **cheapest macOS: M5/M4 4c $0.04** | no dedicated builder | NVMe Cache Volumes | 30-day trial; $100/mo Team | app + profile + label |
| Ubicloud | **cheapest: 4c $0.0025 / 8c $0.005** | **Yes, native 4c $0.0025** | **none** | n/a | GHA cache API only | $2.50/mo credit | pure label swap |
| Self-hosted | Hetzner arm64 4c ~EUR10.49/mo | Yes | Mac mini M4 $799 one-time | native | you manage | hardware cost | you own patching/security |

Citations: GitHub [pricing](https://docs.github.com/en/billing/reference/actions-runner-pricing); Blacksmith [pricing](https://www.blacksmith.sh/pricing) and [sticky disks](https://docs.blacksmith.sh/blacksmith-caching/dependencies-sticky-disks); Depot [runner types](https://depot.dev/docs/github-actions/runner-types), [pricing](https://depot.dev/pricing), [arm Docker](https://depot.dev/blog/docker-arm); WarpBuild [pricing](https://www.warpbuild.com/pricing), [docker builders](https://www.warpbuild.com/products/ci/docker-builders); Namespace [pricing](https://namespace.so/pricing); Ubicloud [pricing](https://www.ubicloud.com/docs/about/pricing).

### macOS specifically (the worst bottleneck)

GitHub's base macOS runner is a weak **3-core M1 at $0.062/min**; its M2 Pro tier is **$0.102/min**. Every third party runs newer M4/M5 silicon (so fewer billed minutes too): Namespace cheapest per-minute (M5/M4 $0.04-0.06), WarpBuild/Blacksmith/Depot $0.08 flat. For our modest macOS volume, per-minute beats any flat-rate plan.

**Drop x86_64 (Intel) macOS now.** GitHub retired the Intel `macos-13` image on 2025-12-04, retires `macos-14` on 2026-11-02, and will not support Intel macOS after the `macos-15` image retires in **Fall 2027**. Apple's macOS 26 "Tahoe" is the last Intel-supporting release; Rosetta 2 general translation ends ~macOS 28 (2027). No third-party provider offers Intel Mac hardware. Shipping arm64-only (or cross-compiling a universal binary from an Apple-silicon host and smoke-testing there) removes the single largest pipeline cost before any migration.

### Docker multi-arch (killing the 55 min QEMU build)

1. **Depot Build (recommended):** drop-in `depot/build-push-action`, native amd64+arm64 simultaneously, auto 50GB layer cache, $0.04/min. ~200 native min/mo at current volume ~= **$8/mo**. Lowest migration effort.
2. **WarpBuild Docker Builders:** same mechanism, from $0.06/min; good if we consolidate on WarpBuild.
3. **Native arm64 runner + matrix (zero extra cost):** `ubuntu-24.04-arm` is free native arm64; split into two jobs + `docker manifest` merge. More YAML, already proven in the `binaries` job.

### Monthly cost model (assumptions stated; adjust to real volume)

GitHub-standard-equivalent minutes/mo assumed: Linux Rust 4,000, Windows 1,500, macOS 2,000, Docker arm64 (QEMU) 1,500, Docker amd64 300.

- **(a) GitHub standard (today):** ~**$156-174/mo net**. Cheap in dollars, but fails the goal (Rust CI 12-35 min, Docker 55 min). The problem is wall-clock, not spend.
- **(b) GitHub larger runners:** ~**$233/mo**, and still QEMU + no persistent Rust cache. Not recommended.
- **(c) Recommended: Blacksmith (compute + sticky-disk Rust cache + macOS) + Depot Build (Docker):** Linux+Windows compute fits inside Blacksmith's 3,000 free min (~$0); macOS ~1,000 min x $0.08 = ~$80 (halve to ~$40 if Intel dropped); Docker ~250 native min x $0.04 = ~$10; storage ~$10-30. **~$100-120/mo, dropping to ~$60-80/mo without Intel macOS, and every targeted pipeline under 10 minutes.** Near cost parity with today.

---

## Recommended plan (phased)

### Phase 0: free config, no spend, no scope change (biggest bang per risk)
1. **CI - Main:** split the release `Perf suite` into its own parallel job; move the `continue-on-error` macOS `Now Playing e2e` off the PR path (main-only); give `rune ubuntu` and `rune (Wayland)` a shared rust-cache key. Target warm PR ~6-7 min.
2. **CD - Release:** `cargo-binstall` cargo-packager instead of compiling from source (keep the 0.11.8 pin the tests assert); add `Swatinem/rust-cache` to `macos-universal`. Saves ~7 min; harden `guard` against the flaky main-CI check.
3. **CD - Server release:** switch the image to native per-arch builds (`ubuntu-22.04` + `ubuntu-22.04-arm`) + manifest merge. 55 min -> ~6-8 min. Keep the attestation retry already on main.
4. **CD - Site:** make `fetch-release.mjs` tolerate "no release yet" (stops the red-on-every-push failure).

### Phase 1: drop Intel macOS (low risk given deprecation, high leverage)
Remove `macos-15-intel`; ship arm64 (or cross-compile the universal binary on Apple silicon, smoke-tested under Rosetta via the existing e2e). Removes the 25-49 min release long pole and ~half the macOS billed cost.

### Phase 2: paid runners (optional, for determinism and speed, ~cost parity)
Adopt Blacksmith (label swap for Linux/Windows/macOS compute + sticky-disk Rust cache) and Depot Build (Docker). Makes CI - Main deterministically < 10 min, removes the macOS queue tail, and takes the server image to ~3-5 min. Pilot one real release build first to confirm how much macOS time is compute vs codesign/notarize (signing is serial and will not shrink).

---

## Decisions required (spend and platform scope are the owner's call)

1. **Drop x86_64 (Intel) macOS?** Recommended yes (deprecated by both GitHub and Apple; no third-party hardware exists). Tradeoff: no native Intel build check (e2e still exercises x86_64 via the universal DMG under Rosetta until ~2027).
2. **Appetite for paid runners (~$60-120/mo)?** Determines whether CI - Main is deterministically < 10 min or just usually < 10 min. Near cost parity with today.
3. **macOS on every PR, or main-only?** The single biggest lever on the 35 min PR tail if we stay on free runners. Tradeoff: catch macOS regressions at merge instead of on the PR.
4. **Keep arm64 in the released server container?** If arm64 container demand is low, shipping amd64-only now drops the server release to ~5 min immediately (the app already ships native arm64 binaries separately).
5. **Accept that the full desktop release stays ~25-40 min** (not < 10 min)? It runs rarely; forcing < 10 min would mean dropping shipped platforms or skipping e2e on the exact bytes we ship.
