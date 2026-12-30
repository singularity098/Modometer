// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! The parts of LV2's C interface the plugin uses, as in the headers of the LV2 specification
//! (core, urid, atom, midi, time, state, ui, options, instance-access).

use std::ffi::{c_char, c_int, c_void, CStr};

pub type Handle = *mut c_void;
pub type Urid = u32;

pub const URID_MAP: &CStr = c"http://lv2plug.in/ns/ext/urid#map";
pub const ATOM_SEQUENCE: &CStr = c"http://lv2plug.in/ns/ext/atom#Sequence";
pub const ATOM_OBJECT: &CStr = c"http://lv2plug.in/ns/ext/atom#Object";
/// What `atom:Object` was called; some hosts still send it.
pub const ATOM_BLANK: &CStr = c"http://lv2plug.in/ns/ext/atom#Blank";
pub const ATOM_STRING: &CStr = c"http://lv2plug.in/ns/ext/atom#String";
pub const ATOM_INT: &CStr = c"http://lv2plug.in/ns/ext/atom#Int";
pub const ATOM_LONG: &CStr = c"http://lv2plug.in/ns/ext/atom#Long";
pub const ATOM_FLOAT: &CStr = c"http://lv2plug.in/ns/ext/atom#Float";
pub const ATOM_DOUBLE: &CStr = c"http://lv2plug.in/ns/ext/atom#Double";
pub const MIDI_EVENT: &CStr = c"http://lv2plug.in/ns/ext/midi#MidiEvent";
pub const TIME_POSITION: &CStr = c"http://lv2plug.in/ns/ext/time#Position";
pub const TIME_SPEED: &CStr = c"http://lv2plug.in/ns/ext/time#speed";
pub const TIME_BEATS_PER_MINUTE: &CStr = c"http://lv2plug.in/ns/ext/time#beatsPerMinute";
pub const STATE_INTERFACE: &CStr = c"http://lv2plug.in/ns/ext/state#interface";
pub const OPTIONS: &CStr = c"http://lv2plug.in/ns/ext/options#options";
pub const INSTANCE_ACCESS: &CStr = c"http://lv2plug.in/ns/ext/instance-access";
pub const UI_PARENT: &CStr = c"http://lv2plug.in/ns/extensions/ui#parent";
pub const UI_RESIZE: &CStr = c"http://lv2plug.in/ns/extensions/ui#resize";
pub const UI_SCALE_FACTOR: &CStr = c"http://lv2plug.in/ns/extensions/ui#scaleFactor";

#[repr(C)]
pub struct Feature {
    pub uri: *const c_char,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct Descriptor {
    pub uri: *const c_char,
    pub instantiate: unsafe extern "C" fn(*const Descriptor, f64, *const c_char, *const *const Feature) -> Handle,
    pub connect_port: unsafe extern "C" fn(Handle, u32, *mut c_void),
    pub activate: Option<unsafe extern "C" fn(Handle)>,
    pub run: unsafe extern "C" fn(Handle, u32),
    pub deactivate: Option<unsafe extern "C" fn(Handle)>,
    pub cleanup: unsafe extern "C" fn(Handle),
    pub extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

// Only constant strings and functions.
unsafe impl Sync for Descriptor {}

#[repr(C)]
pub struct UridMap {
    pub handle: *mut c_void,
    pub map: unsafe extern "C" fn(*mut c_void, *const c_char) -> Urid,
}

/// The header of every atom; its body follows.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Atom {
    /// Of the body, in bytes.
    pub size: u32,
    pub kind: Urid,
}

/// The header of a sequence: the atom, then the unit of its events' times (0: frames).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Sequence {
    pub atom: Atom,
    pub unit: Urid,
    pub pad: u32,
}

/// The header of an event in a sequence; the body follows, padded to 8 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub frames: i64,
    pub body: Atom,
}

/// The start of an object's body; its properties follow.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Object {
    pub id: Urid,
    pub kind: Urid,
}

/// The header of a property; the value's body follows, padded to 8 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Property {
    pub key: Urid,
    pub context: Urid,
    pub value: Atom,
}

pub const STATE_SUCCESS: c_int = 0;
pub const STATE_ERR_BAD_TYPE: c_int = 2;
pub const STATE_IS_POD: u32 = 1;
pub const STATE_IS_PORTABLE: u32 = 2;

pub type Store = unsafe extern "C" fn(*mut c_void, Urid, *const c_void, usize, Urid, u32) -> c_int;
pub type Retrieve = unsafe extern "C" fn(*mut c_void, Urid, *mut usize, *mut Urid, *mut u32) -> *const c_void;

#[repr(C)]
pub struct StateInterface {
    pub save: unsafe extern "C" fn(Handle, Store, *mut c_void, u32, *const *const Feature) -> c_int,
    pub restore: unsafe extern "C" fn(Handle, Retrieve, *mut c_void, u32, *const *const Feature) -> c_int,
}

/// An option the host passes; the list ends with one whose key and value are 0.
#[repr(C)]
pub struct OptionsOption {
    pub context: c_int,
    pub subject: u32,
    pub key: Urid,
    pub size: u32,
    pub kind: Urid,
    pub value: *const c_void,
}

#[repr(C)]
pub struct UiResize {
    pub handle: *mut c_void,
    pub ui_resize: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
}

pub type UiWrite = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
pub struct UiDescriptor {
    pub uri: *const c_char,
    #[allow(clippy::type_complexity)]
    pub instantiate: unsafe extern "C" fn(
        *const UiDescriptor,
        *const c_char,
        *const c_char,
        Option<UiWrite>,
        *mut c_void,
        *mut *mut c_void,
        *const *const Feature,
    ) -> Handle,
    pub cleanup: unsafe extern "C" fn(Handle),
    pub port_event: Option<unsafe extern "C" fn(Handle, u32, u32, u32, *const c_void)>,
    pub extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

unsafe impl Sync for UiDescriptor {}

/// The data of the feature `uri`, if the host passed it.
///
/// # Safety
/// `features` must be null or a null-terminated array, as LV2 says.
pub unsafe fn feature(features: *const *const Feature, uri: &CStr) -> Option<*mut c_void> {
    let mut at = features;
    while !at.is_null() && !(*at).is_null() {
        let f = &**at;
        if !f.uri.is_null() && CStr::from_ptr(f.uri) == uri {
            return Some(f.data);
        }
        at = at.add(1);
    }
    None
}

/// The host's `urid:map`, if it passed one.
///
/// # Safety
/// As for [`feature`].
pub unsafe fn urid_map<'a>(features: *const *const Feature) -> Option<&'a UridMap> {
    feature(features, URID_MAP).and_then(|data| (data as *const UridMap).as_ref())
}

impl UridMap {
    pub fn get(&self, uri: &CStr) -> Urid {
        unsafe { (self.map)(self.handle, uri.as_ptr()) }
    }
}
