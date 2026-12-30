// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! Drives the plugin through its LV2 interface, as a host would.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;

use modometer::lv2::sys::*;
use modometer::lv2::{self, lv2_descriptor, lv2ui_descriptor};
use modometer::store::{MinuteCounts, Store};

/// The host's URIDs: a URI's place in the list, from 1.
#[derive(Default)]
struct Uris(RefCell<Vec<CString>>);

unsafe extern "C" fn map(handle: *mut c_void, uri: *const c_char) -> Urid {
    let uris = &mut *(*(handle as *const Uris)).0.borrow_mut();
    let uri = CStr::from_ptr(uri).to_owned();
    let i = uris.iter().position(|u| *u == uri).unwrap_or_else(|| {
        uris.push(uri);
        uris.len() - 1
    });
    i as Urid + 1
}

#[derive(Default)]
struct Saved(Vec<u8>, Urid, Urid);

unsafe extern "C" fn store(handle: *mut c_void, key: Urid, value: *const c_void, size: usize, kind: Urid, flags: u32) -> c_int {
    assert_eq!(flags, STATE_IS_POD | STATE_IS_PORTABLE);
    *(handle as *mut Saved) = Saved(std::slice::from_raw_parts(value as *const u8, size).to_vec(), key, kind);
    STATE_SUCCESS
}

unsafe extern "C" fn retrieve(handle: *mut c_void, key: Urid, size: *mut usize, kind: *mut Urid, flags: *mut u32) -> *const c_void {
    let saved = &*(handle as *const Saved);
    if saved.1 != key {
        return ptr::null();
    }
    (*size, *kind, *flags) = (saved.0.len(), saved.2, STATE_IS_POD | STATE_IS_PORTABLE);
    saved.0.as_ptr() as *const c_void
}

fn padded(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
    out.resize(out.len().div_ceil(8) * 8, 0);
}

fn words(out: &mut Vec<u8>, words: &[u32]) {
    words.iter().for_each(|w| out.extend_from_slice(&w.to_ne_bytes()));
}

type Ev = (i64, Urid, Vec<u8>);

/// A sequence in an 8-byte aligned buffer.
fn sequence(kind: Urid, events: &[Ev]) -> Vec<u64> {
    let mut body = Vec::new();
    words(&mut body, &[0, 0]);
    for (frames, kind, data) in events {
        body.extend_from_slice(&frames.to_ne_bytes());
        words(&mut body, &[data.len() as u32, *kind]);
        padded(&mut body, data);
    }
    let mut out = Vec::new();
    words(&mut out, &[body.len() as u32, kind]);
    out.extend(body);
    out.chunks(8).map(|c| u64::from_ne_bytes(c.try_into().unwrap())).collect()
}

/// The events in a sequence's buffer.
fn read(buffer: &[u64], kind: Urid) -> Vec<Ev> {
    let bytes: Vec<u8> = buffer.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let word = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
    assert_eq!(word(4), kind);
    let end = 8 + word(0) as usize;
    let mut at = 16;
    let mut out = Vec::new();
    while at < end {
        let frames = i64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap());
        let size = word(at + 8) as usize;
        out.push((frames, word(at + 12), bytes[at + 16..at + 16 + size].to_vec()));
        at += 16 + size.div_ceil(8) * 8;
    }
    assert_eq!(at, end);
    out
}

/// An empty output buffer of `bytes` bytes, as a host hands it over.
fn output(bytes: u32) -> Vec<u64> {
    let mut b = vec![0u64; bytes as usize / 8];
    unsafe { *(b.as_mut_ptr() as *mut Atom) = Atom { size: bytes, kind: 0 } };
    b
}

fn total(store: &Store, profile: &str) -> MinuteCounts {
    let mut all = MinuteCounts::default();
    for m in store.months(profile) {
        store.scan_month(profile, m, true, |l| all.merge(&l.counts));
    }
    all
}

#[test]
fn host_round_trip() {
    let dir = std::env::temp_dir().join(format!("modometer-lv2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::env::set_var("MODOMETER_DATA_DIR", &dir);
    let files = Store::new(dir.clone());
    files.create_profile("Default").unwrap();
    files.create_profile("Drums").unwrap();
    std::fs::write(files.profile_dir("Drums").join("settings.txt"), "hihat-pedal-cc 4\nnote 42 Hi-hat\n").unwrap();
    files.create_profile("Bass").unwrap();
    std::fs::write(files.profile_dir("Bass").join("settings.txt"), "type audio\n").unwrap();

    unsafe {
        let d = &*lv2_descriptor(0);
        assert!(lv2_descriptor(1).is_null() && lv2ui_descriptor(1).is_null());
        assert_eq!(CStr::from_ptr(d.uri), lv2::URI);
        assert_eq!(CStr::from_ptr((*lv2ui_descriptor(0)).uri), lv2::UI_URI);
        // The descriptions hosts read name the same plugin and editor.
        for ttl in [include_str!("../resources/lv2/manifest.ttl"), include_str!("../resources/lv2/modometer.ttl")] {
            for uri in [lv2::URI, lv2::UI_URI] {
                assert!(ttl.contains(&format!("\n<{}>\n", uri.to_str().unwrap())));
            }
        }

        let uris = Uris::default();
        let urid = |uri: &CStr| map(&uris as *const Uris as *mut c_void, uri.as_ptr());
        let (seq, midi, object, float) = (urid(ATOM_SEQUENCE), urid(MIDI_EVENT), urid(ATOM_OBJECT), urid(ATOM_FLOAT));
        let urid_map = UridMap { handle: &uris as *const Uris as *mut c_void, map };
        let feature = Feature { uri: URID_MAP.as_ptr(), data: &urid_map as *const UridMap as *mut c_void };
        let features = [&feature as *const Feature, ptr::null()];
        assert!((d.instantiate)(d, 48000.0, c"/".as_ptr(), [ptr::null()].as_ptr()).is_null(), "urid:map is required");
        let create = |rate: f64| {
            let h = (d.instantiate)(d, rate, c"/".as_ptr(), features.as_ptr());
            assert!(!h.is_null());
            h
        };
        let state = &*((d.extension_data)(STATE_INTERFACE.as_ptr()) as *const StateInterface);
        assert!((d.extension_data)(c"urn:other".as_ptr()).is_null());
        let save = |h: Handle| {
            let mut saved = Saved::default();
            assert_eq!((state.save)(h, store, &mut saved as *mut Saved as *mut c_void, 0, ptr::null()), STATE_SUCCESS);
            assert_eq!(saved.2, urid(ATOM_STRING));
            saved
        };
        let restore = |h: Handle, text: &[u8]| {
            let mut saved = save(h);
            saved.0 = text.to_vec();
            assert_eq!((state.restore)(h, retrieve, &mut saved as *mut Saved as *mut c_void, 0, ptr::null()), STATE_SUCCESS);
        };
        let connect = |h: Handle, port: u32, data: *mut c_void| (d.connect_port)(h, port, data);

        // Everything MIDI passes on as it came, SysEx too; the host's position doesn't. Three real
        // hits, a note-on with velocity 0 (a note-off) and a double trigger of 42, 1 ms later.
        let h = create(48000.0);
        let mut position = Vec::new();
        words(&mut position, &[0, urid(TIME_POSITION)]);
        for (key, value) in [(TIME_BEATS_PER_MINUTE, 128.0f32), (TIME_SPEED, 1.0)] {
            words(&mut position, &[urid(key), 0, 4, float, value.to_bits(), 0]);
        }
        let played: Vec<Ev> = vec![
            (0, midi, vec![0x99, 36, 127]),
            (3, midi, vec![0xF0, 1, 2, 3, 4, 5, 6, 7, 8, 0xF7]),
            (4, midi, vec![0x90, 38, 64]),
            (5, midi, vec![0x90, 38, 0]),
            (6, midi, vec![0x80, 36, 10]),
            (7, midi, vec![0xE0, 5, 60]),
            (8, midi, vec![0x90, 42, 32]),
            (56, midi, vec![0x90, 42, 13]),
        ];
        let mut sent = vec![(0, object, position)];
        sent.extend(played.clone());
        let mut input = sequence(seq, &sent);
        let mut out = output(1024);
        connect(h, lv2::MIDI_IN, input.as_mut_ptr() as *mut c_void);
        connect(h, lv2::MIDI_OUT, out.as_mut_ptr() as *mut c_void);
        // The left output is the right input's buffer, which LV2 allows.
        let l: Vec<f32> = (0..64).map(|i| i as f32 * 0.01).collect();
        let r: Vec<f32> = (0..64).map(|i| i as f32 * -0.02).collect();
        let (mut a, mut b, mut c) = (l.clone(), r.clone(), vec![9.0f32; 64]);
        connect(h, lv2::IN_L, a.as_mut_ptr() as *mut c_void);
        connect(h, lv2::IN_R, b.as_mut_ptr() as *mut c_void);
        connect(h, lv2::OUT_L, b.as_mut_ptr() as *mut c_void);
        connect(h, lv2::OUT_R, c.as_mut_ptr() as *mut c_void);
        (d.activate.unwrap())(h);
        (d.run)(h, 64);
        assert_eq!(read(&out, seq), played);
        assert_eq!((&b, &c), (&l, &r), "audio must pass through unchanged");

        // An output that's too small gets what fits, and one far too small nothing.
        let mut nothing = sequence(seq, &[(0, midi, vec![0xB0, 1, 1]), (1, midi, vec![0xB0, 1, 2])]);
        connect(h, lv2::MIDI_IN, nothing.as_mut_ptr() as *mut c_void);
        let mut small = output(48);
        connect(h, lv2::MIDI_OUT, small.as_mut_ptr() as *mut c_void);
        (d.run)(h, 0);
        assert_eq!(read(&small, seq), vec![(0, midi, vec![0xB0, 1, 1])]);
        small = output(48);
        *(small.as_mut_ptr() as *mut Atom) = Atom { size: 8, kind: 0 };
        connect(h, lv2::MIDI_OUT, small.as_mut_ptr() as *mut c_void);
        (d.run)(h, 0);
        assert_eq!(small[0], 0);
        (d.deactivate.unwrap())(h);
        assert_eq!(save(h).0, b"MODOMETER1\nDefault\n\0");
        (d.cleanup)(h);
        let all = total(&files, "Default");
        let nonzero = |a: &[u32; 128]| a.iter().enumerate().filter(|(_, &n)| n > 0).map(|(i, &n)| (i, n)).collect::<Vec<_>>();
        assert_eq!(all.total, 3);
        assert_eq!(nonzero(&all.notes), vec![(36, 1), (38, 1), (42, 1)]);
        assert_eq!(nonzero(&all.vels), vec![(32, 1), (64, 1), (127, 1)]);
        assert_eq!(all.detail.host_tempo.iter().collect::<Vec<_>>(), vec![(&128, &3)]);

        // The state brings back the profile and the editor's size. This profile reads the hi-hat
        // pedal, whose CC comes with the notes.
        let h = create(48000.0);
        restore(h, b"MODOMETER1\nDrums\nzoom 1.250\nsize 1000 600\n\0");
        assert_eq!(save(h).0, b"MODOMETER1\nDrums\nzoom 1.250\nsize 1000 600\n\0");
        let mut input = sequence(seq, &[(0, midi, vec![0xB9, 4, 127]), (1, midi, vec![0x99, 42, 90])]);
        connect(h, lv2::MIDI_IN, input.as_mut_ptr() as *mut c_void);
        // Ports the host left unconnected are fine.
        (d.activate.unwrap())(h);
        (d.run)(h, 64);
        (d.deactivate.unwrap())(h);
        (d.cleanup)(h);
        let all = total(&files, "Drums");
        assert_eq!((all.total, all.detail.pedal), (1, [0, 0, 0, 0, 0, 0, 0, 1]));

        // An audio profile logs the seconds a signal comes in and ignores notes, but passes them on.
        // At 1 kHz, 3 s of signal then 6 s of silence: 3 s and the 4 s it takes to call it a pause.
        let h = create(1000.0);
        restore(h, b"MODOMETER1\nBass\n\0");
        (d.activate.unwrap())(h);
        for block in 0..90 {
            let mut input = sequence(seq, &[(0, midi, vec![0x90, 60, 100])]);
            let mut out = output(1024);
            let mut audio = vec![if block < 30 { 0.25f32 } else { 0.0 }; 100];
            connect(h, lv2::MIDI_IN, input.as_mut_ptr() as *mut c_void);
            connect(h, lv2::MIDI_OUT, out.as_mut_ptr() as *mut c_void);
            connect(h, lv2::IN_L, audio.as_mut_ptr() as *mut c_void);
            (d.run)(h, 100);
            assert_eq!(read(&out, seq).len(), 1);
        }
        (d.deactivate.unwrap())(h);
        (d.cleanup)(h);
        let all = total(&files, "Bass");
        assert_eq!((all.total, all.notes.iter().sum::<u32>()), (7, 0));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
