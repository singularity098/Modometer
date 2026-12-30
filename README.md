![Modometer](resources/branding/banner.svg)

A VST3 and LV2 plugin for Linux, by Lunar Magma, that counts every note you play, forever.

![Modometer](docs/images/counter.png)

- Counts every MIDI note-on, per **profile** ("Drums" in one instance, "Keys" in another).
- **Audio profiles** count time instead: for an instrument that sends audio (bass, guitar, vocals),
  the counter is a clock of the time you've played, going up by the second while a signal comes in
  and stopping after 4 seconds of silence (see "Audio profiles" below).
- **One hit, one count**: e-drum pads often send a burst of notes for one strike (double triggers).
  A retrigger guard counts repeats of the same drum within 30 ms once (adjustable per profile).
- **Drum map**: name your pads ("Snare", "Crash 2", anything) with **Learn**, per profile, and see
  hits per drum in the stats.
- Changes nothing: audio passes through bit for bit, and MIDI goes on to the next plugin untouched.
- **Any profile's stats**: look at another profile's stats while this one keeps recording.
- **History**: a calendar heatmap of every day you played. Click a day, month or year to see it:
  when you played, and that range in review (time, days, sessions, your busiest day and minute).
  Your streaks and personal bests are always in view.
- **Time played**: how long you played in any range, notes a minute, and the average a day. A minute
  with only a few notes (the start or end of a session) counts as part of a minute, measured against
  your usual pace (see "How time played is worked out" below).
- **Rhythm, no click needed**: the tempo you play at, worked out from your notes (and the project's
  tempo while Reaper's transport plays), with the most common, median and average. **Timing**: how
  far your notes land from an imagined grid that follows your own tempo, which drums sit ahead or
  behind, your swing, and whether you speed up or slow down. Tempo, timing and velocity (how hard you
  play) are shown over the range, so you can see them change.
- **Kit**: per drum, share of hits, how hard you hit it, ghost notes and accents, and drums you
  hardly play; top speed, rolls and fills; ride vs hi-hat; how open you play the hi-hat (if you turn
  on the hi-hat pedal). **Keys** profiles get chords, the notes you play and your likely scale,
  intervals, your range and the key of each session instead.
- The counter screen shows your streak, and celebrates milestones (1,000 notes, 10,000, ...,
  1,000,000 ...; for audio profiles 1 hour, 10, 25, 50, 100 ...), your best day and your busiest
  minute.
- The window can be resized to any shape: drag the edge of the plugin window and the layout scales
  and stretches to fill it (each side from 0.75x to 3x of the default 800 x 450). Each instance
  remembers its size.
- Very light: the audio thread only pushes a few bytes per note into a lock-free queue (an audio
  profile also scans each block for its peak). All analysis runs on a background thread. The window
  draws only when something changes. Saves happen every 30 seconds, and only if you played.

![History](docs/images/history.png)

![Rhythm](docs/images/rhythm.png)

## Counting only what you play (Reaper)

The plugin can't tell a note you played from a note played back from a MIDI item. To count only
your playing, put it in the track's **Input FX**, not the normal FX chain:

1. Open the track's **Input FX** chain: in the mixer, click **IN FX** above the track's FX slots
   (right-clicking the FX button on the track panel also offers it).
2. Add **Modometer (Lunar Magma)**.
3. Record-arm the track with record monitoring on, as you would to play live.

Input FX only see the live input, so playback is never counted. Put your instrument in the normal FX
chain as usual. Each instance has its own profile, saved with the project.

## Audio profiles: time played

When you create a profile (profile menu, **New profile…**), pick **MIDI · notes** (the usual note
counter) or **Audio · time**. An audio profile ignores MIDI and listens to the audio coming through
the plugin instead:

- Playing is a signal louder than -50 dBFS. While it comes in, the counter (hours:minutes:seconds)
  goes up by the second and shows **playing**.
- Short pauses keep the clock running. After 4 seconds of silence it stops, until you play again.
  Those 4 seconds count as playing (the clock showed them).
- The stats show the time played on the **History** page (calendar, when you play, sessions, best day
  and week). The note pages (Rhythm, Kit/Keys) and the Drums view don't apply, so they're hidden.
  Milestones are in hours played.
- Put it in the track's Input FX like the MIDI counter, so only your live input is timed. The audio
  still passes through untouched.

To change the threshold, edit `audio-threshold-db -50` in the profile's `settings.txt` (a noisy
pickup may need -40). A profile's type is set when it's created; MIDI profiles work as before.

## Drums: names, Learn and the retrigger guard

![Drums](docs/images/drums.png)

Click **Drums** on the counter screen.

- **Learn**: press it, hit a pad, then type a name or pick one (Kick, Snare, Crash 2, …) and Save.
  You can also click any line under **Recent hits** to name that note, or a named drum to rename or
  remove it. Give several notes the same name (say the snare's head and rim) to count them as one
  drum. Names belong to the profile.
- **Recent hits** shows every note-on that arrives: note, name, velocity, and the time since the
  same drum's last note. Hits the guard dropped show as *ignored*. If one strike of a pad shows
  several lines, that's what your module is sending.
- **Retrigger guard**: hits of the same drum closer together than this count once. 30 ms by default
  (Off, 10–150 ms). Real strokes on one drum are rarely closer than 40–50 ms; e-drum double triggers
  usually come within 5–20 ms.

The stats view's **Kit** page has the hits per named drum (unnamed notes as Other).

- **Hi-hat pedal**: turn it on to read the pedal's position (MIDI CC 4) with every hi-hat hit, for
  the Kit page's "how open" chart. It maps CC 4 to the plugin's "Hi-hat pedal" parameter. It's off
  by default: check that your hi-hat still sounds right in Reaper with it on (the CC should still
  reach your drum plugin).

Naming your drums also tells Modometer the profile is a drum kit, which turns on the drum analysis
(rolls, fills, per-drum dynamics and timing). Names like "Kick", "Snare", "Tom 1", "Hi-hat", "Ride"
say what each drum is; unnamed notes count by their General MIDI meaning.

## The stats pages

The stats open on the profile that's recording. Click its name at the top to see another profile's:
that only changes what you're looking at, and your playing still goes to the recording profile, named
beside it. To change which profile records, use the profile menu on the counter screen.

Pick a range (**Day**, **Week**, **Month**, **Year** or **All**) and step through it with the arrows,
or click the calendar. Changing the range keeps you at the date you're looking at; click the selected
one again to go back to now. Hover over anything for the numbers.

- **History**: the calendar, brighter for more, with the range you're looking at outlined. Click a
  day or a month's name to go there. With more than a year of playing, **All** shows a row per year
  and a cell per week; click a week or a year. Under it, when you play (weekdays by hour, or one day
  in steps of five minutes) and the range in review. Pick **Year** for your year in review.
- **Rhythm**: tempo, velocity and timing over the range (below).
- **Kit** (drum profiles) or **Keys** (others).

  ![Kit](docs/images/kit.png)

  ![Keys](docs/images/keys.png)

### How tempo and timing are worked out

You don't need a click or the DAW's tempo. Every couple of seconds Modometer looks at the notes
you just played (a few seconds either side of each): the gaps between them vote for the beat, with
kick and snare counting most and hi-hats least, and tempos around 115 BPM preferred, so a groove
with eighth-note hi-hats isn't taken for double time. Like any beat tracker it can't always tell
a tempo from its half or double: very slow or very fast playing (below about 80 or above 160 BPM)
may show at half or twice the tempo you'd count.

Then it fits a grid of sixteenths (or triplets) to your notes, following your tempo and phase as
you play. **Timing** is how far each note lands from the nearest grid line: steadiness, not whether
you kept a tempo you never set. As a rough guide, under 6 ms is very tight, under 11 ms tight. Grace
notes, flams and 32nds are left out, and so is free-time playing (no steady rhythm, no tempo).
Per drum, the offsets show which drums you play ahead of or behind the others (a laid-back snare,
say). **Swing** is where the off-beat lands in the beat: 50 % straight, 67 % triplet swing. **Drift**
is how much the tempo rose or fell over a minute of steady playing.

The **project tempo** (Played / Project on the Rhythm page) is Reaper's tempo, logged only while
the transport plays.

### How time played is worked out

The logs keep one line per minute you played in, so the minutes logged are an upper bound: a
minute where you hit two notes and stopped counts as a whole one. So Modometer also estimates. It
learns your pace from the last 90 days: the minutes in the middle of a session (with played minutes
on both sides) show what steady playing looks like, and half their median is a "full minute". A
minute with that many notes or more counts as a whole minute; one with fewer counts in proportion
(a quarter of the notes, a quarter of a minute). With less than ten mid-session minutes to go on,
every logged minute counts in full. Hover over "About … played" to see the logged time and the
pace. Very slow, sparse playing will read a little low.

## Building and installing

To get a build without compiling (no GitHub account needed), download the `.tar.gz` of the
[latest release](https://github.com/singularity098/modometer/releases/latest), or of the
[development build](https://github.com/singularity098/modometer/releases/tag/dev) of the newest
code. Extract it and copy `Modometer.vst3` into `~/.vst3`, or `Modometer.lv2` into `~/.lv2` (delete
an older one there first, and `MIDI-Counter.vst3` from before the rename, if any). It needs glibc 2.35 or newer (Ubuntu 22.04 and later, and most current distros).

The two formats do the same and share your profiles, so one is enough: pick the VST3 unless your host
does better with LV2. A track with both counts every note twice, and a project keeps using the format
it was saved with. The LV2's window needs a host that runs it in the same process as the plugin (LV2's
"instance access"), on X11.

Once a day the plugin's window looks whether there's a newer build and shows a notice that opens
its release page; click the logo to turn that off or to include development builds. It never
downloads or installs anything.

To build it yourself you need Rust (stable); X11 and OpenGL are loaded at run time.

```bash
./scripts/bundle.sh --install
```

This builds `Modometer.vst3` and `Modometer.lv2` in `target/bundle` and copies them to `~/.vst3` and
`~/.lv2`, replacing older builds (and removing `MIDI-Counter.vst3` from before the rename). Rescan plugins in Reaper.

## Your data

Counts are saved in `~/.local/share/modometer/profiles/<profile>/` (or under `$XDG_DATA_HOME`).
`.local` is a hidden folder: press Ctrl+H in your file manager to see it. To keep the data in a
synced folder, move that `modometer` folder there and symlink it back.

Each profile's folder holds its month logs, `totals.cache`, and `settings.txt` (drum names, the
retrigger guard and the hi-hat pedal):

```
retrigger-ms 30
hihat-pedal-cc 4
note 36 Kick
note 38 Snare
```

`hihat-pedal-cc` is only there when the hi-hat pedal is on. An audio profile's `settings.txt` starts
with `type audio` and `audio-threshold-db -50`.

The plugin rewrites `settings.txt` when you change something in the Drums view, and picks up edits
made by hand within 30 seconds.

Each month is one small text file you can read or back up, one line per minute you played:

```
2026-11-05T15:04Z 212 n36:40,38:22,42:150 v64:12,100:200
```

That's the UTC minute, the number of notes, then how often each note (`n`) and each velocity (`v`)
came up. More fields follow with the analysis (tempo, timing, ...), listed in
[docs/Requirements.md](docs/Requirements.md). Files are only ever appended to.

An audio profile's lines hold seconds of playing instead of notes (`2026-11-05T15:04Z 42`).

When a month is over (from the month after next), Modometer compacts it: one line per minute,
gzipped, as `2026-09.log.gz`. Read it with `zcat` or `zless`. That keeps a year of playing to a few
MB and one file per month. Older versions of the plugin don't read compacted months.

## Development

```bash
cargo test
```

```bash
cargo run --example preview
```

`preview` opens the window on its own with made-up data (`--stats` or `--kit` to start on the stats
or drums view, `--page history|rhythm|kit` for a stats page, `--span day|week|month|year|all` for its
range, `--stats-of Drums` for the stats of a profile that isn't recording, `--profile Drums` for the
drum kit,
`--profile Bass` for an audio profile, `--size 1200x500` for another window size,
`--screenshot file.png` to save a frame and exit).

```bash
cargo run --example embed_test -- 6 --resize
```

`embed_test` embeds the editor into a parent window through the VST3 view interface, as a host does,
for the given number of seconds (`--resize` grows the window halfway through).

To take screenshots without a display:

```bash
xvfb-run -a -s "-screen 0 1024x768x24 +extension GLX" cargo run --example preview -- --stats --screenshot out.png
```

`MODOMETER_DATA_DIR` points the plugin at another data folder (the tests and tools use it).

## License

MIT. The Jost font is under the SIL Open Font License (`resources/fonts/OFL.txt`).

<p align="center">
  <sub>Modometer is free software by</sub><br><br>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="resources/branding/lunar-magma-dark.svg">
    <img src="resources/branding/lunar-magma-light.svg" alt="Lunar Magma" width="200">
  </picture>
</p>
