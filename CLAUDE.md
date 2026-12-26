# CLAUDE.md

Guidance for Claude when working in this repository. Keep it up to date: when a decision,
convention or command changes, update it in the same commit.

## Project

Modometer: a VST3 plugin (Linux, Reaper) in Rust that counts every MIDI note played, per profile,
forever, with stats. Audio profiles count the time an audio signal comes in instead. Vendor
"Lunar Magma" (owner, 2026-12-21; was "Kaia"). MIT.

- **Requirements and decisions**: `docs/Requirements.md` is the source of truth; record new decisions
  there.

## Git workflow

- **Commit and push directly to `main`.** Don't create feature branches or open pull requests
  unless the owner asks for one.
- Claude Code setups (the web version especially) may create their own working branch for the
  session. Even then, don't use that branch: commit on `main` and push `main`
  (`git push origin HEAD:main`). Don't push the session branch.
- This is a solo project: branches and PRs add very little here and create unwanted overhead.

## Fixed decisions (don't revisit without the owner)

- VST3 only (no LV2 for now), Linux only, Reaper is the test host.
- MIT license, so no GPL dependencies: VST3 goes through the `vst3` crate (MIT/Apache) and our own
  layer in `src/vst3/`, not nih-plug (its VST3 bindings are GPLv3).
- Count only what's played: in Reaper the plugin goes in Input FX. The plugin itself counts every
  note-on with velocity > 0 that passes the per-profile retrigger guard (default 30 ms per drum).
- Two profile types: MIDI (counts notes, as always) and audio (`type audio` in `settings.txt`: logs
  seconds with a signal above -50 dBFS, the counter stops after 4 s of silence; the hold counts).
  Audio profiles store seconds as the log line's total, so everything built on totals works.
- Never modify audio or MIDI: audio is copied through, and there's no MIDI output bus, so the host
  passes MIDI on.
- Storage: append-only per-month text logs, one line per minute (see Requirements). Velocity is kept.
  Months older than last month are compacted to `YYYY-MM.log.gz` (flate2, pure-Rust miniz_oxide).
  A host runs every instance in one process, so files are replaced with `store::write_atomic` (a
  temporary name per write, not per process).
- Analysis (tempo, timing against a grid fitted to the playing, rolls, chords, ...) runs on the
  saver thread, never the audio thread. The hi-hat pedal (CC 4 via `IMidiMapping`) stays opt-in.
- Look: plain near-black background, Jost, Xythos's Iris gradient (#c688d6, #a85eea, #7278fe).
- Light on CPU: nothing on the audio thread but a ring-buffer push (and, for audio profiles only, one
  peak scan per block); the UI draws only on change.
- Stats view: few tabs and toggles, few bar graphs; the calendar heatmap is the favourite (owner,
  2026-12-24). So: three pages (History, Rhythm, Kit/Keys), the calendar is how you get around, amounts
  are drawn with `heat()` (`src/ui/mod.rs`), and bars are only for lists that compare lengths.
- The editor resizes to any shape (each side 0.75x-3x of 800 x 450): draw code uses `self.w()`,
  `self.h()`, `self.extra()` and `self.columns()`, never the 800 x 450 constants.

## Layout

```
src/store.rs        Log format (counts + analysis fields), profiles, month files, compaction, totals cache
src/session.rs      Per-instance state: RT ring buffer, audio gate, pending minutes, saver thread (analysis,
                    autosave, compaction, records), profile switching, editor size
src/analyze.rs      Played tempo, grid fit, timing, swing, drift, rolls, fills, speed, chords, intervals
src/stats.rs        Ranges and buckets in local time, histograms, summaries, sessions, history and streaks,
                    scale guess, chord names, GM drum names
src/kit.rs          Per-profile settings.txt: profile type (MIDI or audio), audio threshold, drum map
                    (note -> name), retrigger guard, hi-hat pedal CC, roles
src/ui/             The editor: baseview + femtovg (mod.rs: counter, stats frame, heatmaps), stats pages (pages.rs),
                    Drums view (kit.rs), colours and helpers (theme.rs)
src/vst3/           VST3 factory and component (mod.rs), editor view embedding (view.rs)
examples/preview.rs     The window on its own with fake data; --stats, --kit, --page <name>, --span <name>,
                        --profile <name> (Bass is an audio profile), --size WxH, --screenshot <png>
examples/embed_test.rs  Embeds the editor via IPlugView into a parent window, like a host; --resize
tests/vst3_host.rs      Drives the plugin through its VST3 interfaces
scripts/bundle.sh       Builds "Modometer.vst3" (--install copies to ~/.vst3)
scripts/branding.py     Writes the icon and banner SVGs to resources/branding/ (needs fonttools, uharfbuzz);
                        scripts/branding_png.js renders them to PNG
resources/branding/     Icon (Velocity dots M) and README banner, SVG and PNG
resources/fonts/        Jost (OFL)
```

## Commands

- Test: `cargo test`
- Bundle and install: `./scripts/bundle.sh --install`
- CI: `.github/workflows/build.yml` tests and bundles every push on ubuntu-22.04 (glibc 2.35) and
  uploads `Modometer.vst3` as an artifact. Keep it green.
- Screenshots without a display:
  `xvfb-run -a -s "-screen 0 1024x768x24 +extension GLX" cargo run --example preview -- --stats --screenshot out.png`
- `MODOMETER_DATA_DIR` overrides the data folder (tests and tools use it).

New source files start with `// SPDX-License-Identifier: MIT` and `// Copyright (c) 2026 singularity098`.

## Versions, builds and updates

(owner, 2026-12-23) The version is in `Cargo.toml` (each part 255 at most; hosts get the version
only), the build is the `build.yml` run number (never rename the file: that restarts the count), the
channel release, dev or local (`APP_BUILD` / `APP_CHANNEL` at compile time). CI publishes main to the
rolling `dev` pre-release and a `v<version>` tag as a release (`.github/scripts/publish-release.sh`).
`src/update.rs` has the About line and the daily update check (off by default in local builds; set in
the About box, kept in `update.json` in the data folder): it only notifies and links, never downloads
or installs, and never runs on the audio thread; `ModuleExit` waits for threads still running (checks,
stats loading): hand any new one to `update::keep`. Keep Actions artifact names (Yoink follows them).
Never create a version tag or release without asking.

(owner, 2026-12-25) Everything about the update check (on/off, Releases/Dev builds, Check Now
with its answer, Get it) is in the About dialog, not in the settings, in every one of the owner's
desktop apps. Check Now checks at once, whatever the daily limit and the on/off say.

## Lunar Magma, About and the license

- Lunar Magma is the name the owner publishes this software under (owner, 2026-12-21). The About box (`draw_about` in `src/ui/mod.rs`, opened by clicking the logo on the counter; preview: `--about`) shows its logo, drawn as paths in our gradient (`src/ui/lunar_magma.rs`); the README uses `resources/branding/lunar-magma-*.svg`.
