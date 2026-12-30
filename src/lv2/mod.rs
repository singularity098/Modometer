// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! The LV2 plugin, on its own small layer over LV2's C interface ([`sys`]).
//!
//! It does what the VST3 plugin does, with the same state and the same editor. What differs:
//!
//! - LV2 hosts don't pass MIDI around a plugin, so it has a MIDI output, and copies every MIDI event
//!   there as it came in, byte for byte.
//! - The hi-hat pedal's CC arrives with the notes, so there's no parameter for it.
//! - The host's tempo and transport come as `time:Position` events, only when they change.
//!
//! The library is the same file as the VST3's; `resources/lv2` describes the plugin to hosts.

pub mod sys;
mod ui;

use std::cell::UnsafeCell;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;

use crate::session::{self, AudioGate, Guard, Shared, NO_PEDAL};
use crate::store::{self, Store};
use sys::{Atom, Descriptor, Event, Feature, Handle, Object, Property, Retrieve, Sequence, StateInterface, UiDescriptor, Urid, UridMap};
use sys::{ATOM_BLANK, ATOM_DOUBLE, ATOM_FLOAT, ATOM_INT, ATOM_LONG, ATOM_OBJECT, ATOM_SEQUENCE, ATOM_STRING, MIDI_EVENT};
use sys::{STATE_ERR_BAD_TYPE, STATE_INTERFACE, STATE_IS_POD, STATE_IS_PORTABLE, STATE_SUCCESS, TIME_BEATS_PER_MINUTE, TIME_POSITION, TIME_SPEED};

/// The plugin's identity in projects: never change it.
pub const URI: &CStr = c"https://github.com/singularity098/modometer";
pub const UI_URI: &CStr = c"https://github.com/singularity098/modometer#ui";
/// The key the state is saved under.
const STATE_URI: &CStr = c"https://github.com/singularity098/modometer#state";

// The ports, as resources/lv2/modometer.ttl lists them.
pub const MIDI_IN: u32 = 0;
pub const MIDI_OUT: u32 = 1;
pub const IN_L: u32 = 2;
pub const IN_R: u32 = 3;
pub const OUT_L: u32 = 4;
pub const OUT_R: u32 = 5;
const PORTS: usize = 6;

struct Urids {
    sequence: Urid,
    object: Urid,
    blank: Urid,
    string: Urid,
    int: Urid,
    long: Urid,
    float: Urid,
    double: Urid,
    midi: Urid,
    position: Urid,
    speed: Urid,
    bpm: Urid,
    state: Urid,
}

impl Urids {
    fn new(map: &UridMap) -> Urids {
        Urids {
            sequence: map.get(ATOM_SEQUENCE),
            object: map.get(ATOM_OBJECT),
            blank: map.get(ATOM_BLANK),
            string: map.get(ATOM_STRING),
            int: map.get(ATOM_INT),
            long: map.get(ATOM_LONG),
            float: map.get(ATOM_FLOAT),
            double: map.get(ATOM_DOUBLE),
            midi: map.get(MIDI_EVENT),
            position: map.get(TIME_POSITION),
            speed: map.get(TIME_SPEED),
            bpm: map.get(TIME_BEATS_PER_MINUTE),
            state: map.get(STATE_URI),
        }
    }

    /// A number atom's value.
    fn number(&self, kind: Urid, body: &[u8]) -> Option<f64> {
        Some(if kind == self.float {
            f32::from_ne_bytes(body.get(..4)?.try_into().ok()?) as f64
        } else if kind == self.double {
            f64::from_ne_bytes(body.get(..8)?.try_into().ok()?)
        } else if kind == self.int {
            i32::from_ne_bytes(body.get(..4)?.try_into().ok()?) as f64
        } else if kind == self.long {
            i64::from_ne_bytes(body.get(..8)?.try_into().ok()?) as f64
        } else {
            return None;
        })
    }
}

/// What only the audio thread touches, or the host while it isn't running the plugin.
struct Audio {
    ports: [*mut c_void; PORTS],
    guard: Guard,
    gate: AudioGate,
    /// Samples since the plugin started.
    clock: u64,
    /// The host's tempo and transport, as last heard.
    bpm: f64,
    playing: bool,
}

/// An instance. The editor reaches `shared` through the host's instance-access, on another thread.
struct Plugin {
    shared: Arc<Shared>,
    urids: Urids,
    rate: f64,
    audio: UnsafeCell<Audio>,
}

/// Rounds up to the 8 bytes atoms are padded to.
fn pad(n: usize) -> usize {
    n.div_ceil(8) * 8
}

/// Splits a header off the front of some bytes.
fn header<T: Copy>(bytes: &[u8]) -> Option<(T, &[u8])> {
    let (head, rest) = bytes.split_at_checked(size_of::<T>())?;
    // T is one of `sys`'s headers: plain numbers, which any bytes make.
    Some((unsafe { ptr::read_unaligned(head.as_ptr() as *const T) }, rest))
}

/// The events of a sequence, from the bytes after its header: frame, type and body.
fn events(mut bytes: &[u8]) -> impl Iterator<Item = (i64, Urid, &[u8])> {
    std::iter::from_fn(move || {
        let (event, rest) = header::<Event>(bytes)?;
        let size = event.body.size as usize;
        let body = rest.get(..size)?;
        bytes = rest.get(pad(size)..).unwrap_or(&[]);
        Some((event.frames, event.body.kind, body))
    })
}

/// Appends events to the host's output buffer.
struct Output {
    buffer: *mut u8,
    /// Bytes the buffer holds and bytes written, with the sequence's header.
    capacity: usize,
    len: usize,
}

impl Output {
    /// Starts an empty sequence. The host says in the atom's size how much fits.
    unsafe fn new(port: *mut c_void, urids: &Urids) -> Option<Output> {
        let atom = port as *mut Atom;
        if atom.is_null() {
            return None;
        }
        let capacity = (*atom).size as usize;
        if capacity < size_of::<Sequence>() {
            *atom = Atom { size: 0, kind: 0 };
            return None;
        }
        let empty = Atom { size: (size_of::<Sequence>() - size_of::<Atom>()) as u32, kind: urids.sequence };
        *(port as *mut Sequence) = Sequence { atom: empty, unit: 0, pad: 0 };
        Some(Output { buffer: port as *mut u8, capacity, len: size_of::<Sequence>() })
    }

    /// Adds an event, if it fits.
    unsafe fn push(&mut self, frames: i64, kind: Urid, body: &[u8]) {
        let size = size_of::<Event>() + pad(body.len());
        if self.capacity - self.len < size {
            return;
        }
        let at = self.buffer.add(self.len);
        *(at as *mut Event) = Event { frames, body: Atom { size: body.len() as u32, kind } };
        let to = at.add(size_of::<Event>());
        ptr::copy_nonoverlapping(body.as_ptr(), to, body.len());
        ptr::write_bytes(to.add(body.len()), 0, pad(body.len()) - body.len());
        self.len += size;
        (*(self.buffer as *mut Atom)).size = (self.len - size_of::<Atom>()) as u32;
    }
}

impl Audio {
    /// Hears the host's tempo and transport from a `time:Position` object's body.
    fn position(&mut self, urids: &Urids, body: &[u8]) {
        let Some((object, mut rest)) = header::<Object>(body) else { return };
        if object.kind != urids.position {
            return;
        }
        while let Some((property, after)) = header::<Property>(rest) {
            let size = property.value.size as usize;
            let Some(value) = after.get(..size).map(|v| urids.number(property.value.kind, v)) else { break };
            match value {
                Some(v) if property.key == urids.bpm => self.bpm = v,
                Some(v) if property.key == urids.speed => self.playing = v != 0.0,
                _ => {}
            }
            rest = after.get(pad(size)..).unwrap_or(&[]);
        }
        self.guard.set_host_tempo(self.playing, self.bpm);
    }

    /// Counts the block's note-ons and passes its MIDI on.
    unsafe fn midi(&mut self, plugin: &Plugin, counts: bool) {
        let urids = &plugin.urids;
        let mut out = Output::new(self.ports[MIDI_OUT as usize], urids);
        let input = self.ports[MIDI_IN as usize] as *const Sequence;
        if input.is_null() || (*input).atom.kind != urids.sequence {
            return;
        }
        let size = ((*input).atom.size as usize).saturating_sub(size_of::<Sequence>() - size_of::<Atom>());
        let bytes = std::slice::from_raw_parts(input.add(1) as *const u8, size);
        let pedal_cc = plugin.shared.pedal_cc();
        if pedal_cc == 0 {
            self.guard.pedal = NO_PEDAL;
        }
        self.guard.set_host_tempo(self.playing, self.bpm);
        let mut minute = None;
        for (frames, kind, body) in events(bytes) {
            if kind == urids.object || kind == urids.blank {
                self.position(urids, body);
            }
            if kind != urids.midi {
                continue;
            }
            if let Some(out) = &mut out {
                out.push(frames, kind, body);
            }
            match *body {
                // A note-on (with velocity 0 it's a note-off).
                [status, note, vel] if counts && status & 0xF0 == 0x90 && note < 128 && (1..128).contains(&vel) => {
                    let m = *minute.get_or_insert_with(|| store::now_minute() as u32);
                    let at = self.clock + frames.max(0) as u64;
                    plugin.shared.note_on(&mut self.guard, at, plugin.rate, m, note, vel);
                }
                [status, cc, value] if pedal_cc != 0 && status & 0xF0 == 0xB0 && cc == pedal_cc => {
                    self.guard.pedal = value & 127;
                }
                _ => {}
            }
        }
    }

    /// The peak level of the inputs.
    unsafe fn input_peak(&self, n: usize) -> f32 {
        [IN_L, IN_R]
            .map(|p| self.ports[p as usize] as *const f32)
            .into_iter()
            .filter(|p| !p.is_null())
            .map(|p| session::peak32(std::slice::from_raw_parts(p, n)))
            .fold(0.0, f32::max)
    }

    /// Copies the inputs to the outputs. Hosts may give any of them the same buffer (the left
    /// output can be the right input), so both samples of a frame are read before either is written.
    unsafe fn copy_audio(&self, n: usize) {
        let port = |p: u32| self.ports[p as usize] as *mut f32;
        let (in_l, in_r, out_l, out_r) = (port(IN_L), port(IN_R), port(OUT_L), port(OUT_R));
        if in_l == out_l && in_r == out_r {
            return;
        }
        for i in 0..n {
            let l = if in_l.is_null() { 0.0 } else { *in_l.add(i) };
            let r = if in_r.is_null() { 0.0 } else { *in_r.add(i) };
            if !out_l.is_null() {
                *out_l.add(i) = l;
            }
            if !out_r.is_null() {
                *out_r.add(i) = r;
            }
        }
    }
}

unsafe extern "C" fn instantiate(_: *const Descriptor, rate: f64, _bundle: *const c_char, features: *const *const Feature) -> Handle {
    let Some(map) = sys::urid_map(features) else {
        eprintln!("Modometer: the host has no urid:map");
        return ptr::null_mut();
    };
    let shared = Shared::new(Store::new(store::default_root()));
    shared.start();
    let audio = Audio {
        ports: [ptr::null_mut(); PORTS],
        guard: Guard::default(),
        gate: AudioGate::default(),
        clock: 0,
        bpm: 0.0,
        playing: false,
    };
    let rate = if rate > 0.0 { rate } else { 48000.0 };
    Box::into_raw(Box::new(Plugin { shared, urids: Urids::new(map), rate, audio: UnsafeCell::new(audio) })) as Handle
}

unsafe extern "C" fn connect_port(handle: Handle, port: u32, data: *mut c_void) {
    let audio = &mut *(*(handle as *const Plugin)).audio.get();
    if let Some(p) = audio.ports.get_mut(port as usize) {
        *p = data;
    }
}

unsafe extern "C" fn activate(handle: Handle) {
    let plugin = &*(handle as *const Plugin);
    let audio = &mut *plugin.audio.get();
    // The clock stopped meanwhile; forget old hits so a gap can't look short.
    audio.guard.reset();
    audio.gate.reset();
}

unsafe extern "C" fn run(handle: Handle, samples: u32) {
    let plugin = &*(handle as *const Plugin);
    let audio = &mut *plugin.audio.get();
    let n = samples as usize;
    let timed = plugin.shared.is_audio();
    if timed && n > 0 {
        let peak = audio.input_peak(n);
        plugin.shared.audio_block(&mut audio.gate, audio.clock, n as u64, plugin.rate, peak);
    }
    audio.midi(plugin, !timed);
    audio.clock += n as u64;
    audio.copy_audio(n);
}

unsafe extern "C" fn deactivate(handle: Handle) {
    let plugin = &*(handle as *const Plugin);
    plugin.shared.stop_playing();
    // A good moment to save.
    plugin.shared.save();
}

unsafe extern "C" fn cleanup(handle: Handle) {
    let plugin = Box::from_raw(handle as *mut Plugin);
    plugin.shared.shutdown();
}

unsafe extern "C" fn save(handle: Handle, store: sys::Store, to: *mut c_void, _flags: u32, _: *const *const Feature) -> c_int {
    let plugin = &*(handle as *const Plugin);
    let mut text = plugin.shared.save_state();
    // An atom:String ends with a 0.
    text.push(0);
    store(to, plugin.urids.state, text.as_ptr() as *const c_void, text.len(), plugin.urids.string, STATE_IS_POD | STATE_IS_PORTABLE)
}

unsafe extern "C" fn restore(handle: Handle, retrieve: Retrieve, from: *mut c_void, _flags: u32, _: *const *const Feature) -> c_int {
    let plugin = &*(handle as *const Plugin);
    let (mut size, mut kind, mut flags) = (0, 0, 0);
    let text = retrieve(from, plugin.urids.state, &mut size, &mut kind, &mut flags) as *const u8;
    if text.is_null() {
        // Nothing saved: keep what there is.
        return STATE_SUCCESS;
    }
    if kind != plugin.urids.string {
        return STATE_ERR_BAD_TYPE;
    }
    let text = std::slice::from_raw_parts(text, size);
    plugin.shared.load_state(text.strip_suffix(&[0]).unwrap_or(text));
    STATE_SUCCESS
}

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    static STATE: StateInterface = StateInterface { save, restore };
    if !uri.is_null() && CStr::from_ptr(uri) == STATE_INTERFACE {
        &STATE as *const StateInterface as *const c_void
    } else {
        ptr::null()
    }
}

static DESCRIPTOR: Descriptor = Descriptor {
    uri: URI.as_ptr(),
    instantiate,
    connect_port,
    activate: Some(activate),
    run,
    deactivate: Some(deactivate),
    cleanup,
    extension_data,
};

/// The library's plugins, for LV2 hosts.
#[no_mangle]
pub extern "C" fn lv2_descriptor(index: u32) -> *const Descriptor {
    if index == 0 { &DESCRIPTOR } else { ptr::null() }
}

/// The library's editors, for LV2 hosts.
#[no_mangle]
pub extern "C" fn lv2ui_descriptor(index: u32) -> *const UiDescriptor {
    if index == 0 { &ui::DESCRIPTOR } else { ptr::null() }
}
