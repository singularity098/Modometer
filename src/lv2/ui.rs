// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! The LV2 editor: the same window as the VST3's, embedded into the host's X11 window.
//!
//! It needs the host's instance-access (the editor in the same process as the plugin), since it
//! shows and changes the instance's [`Shared`]. The window follows its parent's size, and the size is
//! kept in the instance's state.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::num::NonZeroU32;
use std::ptr;
use std::sync::{mpsc, Arc};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::sys::*;
use super::{Plugin, UI_URI, URI};
use crate::session::Shared;
use crate::ui::{self, Editor, Options, Parent};

struct Ui {
    window: baseview::Window,
}

/// The content scale the host asks for with its `ui:scaleFactor` option, or 1.
unsafe fn scale_factor(features: *const *const Feature) -> f32 {
    let (Some(map), Some(options)) = (urid_map(features), feature(features, OPTIONS)) else { return 1.0 };
    let (key, float) = (map.get(UI_SCALE_FACTOR), map.get(ATOM_FLOAT));
    let mut at = options as *const OptionsOption;
    while !at.is_null() && ((*at).key != 0 || !(*at).value.is_null()) {
        let o = &*at;
        if o.key == key && o.kind == float && o.size == 4 && !o.value.is_null() {
            let scale = *(o.value as *const f32);
            return if scale.is_finite() { scale.clamp(1.0, 4.0) } else { 1.0 };
        }
        at = at.add(1);
    }
    1.0
}

/// Opens the editor in the window `parent`: the window and its X11 id.
fn open(shared: &Arc<Shared>, parent: &Parent, w: u32, h: u32, scale: f32) -> Option<(baseview::Window, u64)> {
    for settings in ui::window_settings(w, h) {
        let settings = settings.with_parent(parent);
        let shared = Arc::clone(shared);
        let (tx, rx) = mpsc::channel();
        let window = baseview::Window::create(settings, move |ctx| {
            let id = match ctx.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Xlib(x)) => x.window,
                Ok(RawWindowHandle::Xcb(x)) => x.window.get() as u64,
                _ => 0,
            };
            let _ = tx.send(id);
            Editor::new(ctx, shared, Options { remember_size: Some(scale), ..Options::default() })
        });
        if let (Ok(window), Ok(id)) = (window, rx.try_recv()) {
            return Some((window, id));
        }
    }
    None
}

/// Keeps the library in memory until the process ends. LV2 has no call before a host unloads it, and
/// a thread of the editor (an update check, the stats loading) can still be running then.
fn stay_loaded() {
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(stay_loaded as fn() as *const c_void, &mut info) != 0 && !info.dli_fname.is_null() {
            // Never closed: that's the point.
            libc::dlopen(info.dli_fname, libc::RTLD_LAZY | libc::RTLD_NOLOAD | libc::RTLD_NODELETE);
        }
    }
}

unsafe extern "C" fn instantiate(
    _: *const UiDescriptor,
    plugin_uri: *const c_char,
    _bundle: *const c_char,
    _write: Option<UiWrite>,
    _controller: *mut c_void,
    widget: *mut *mut c_void,
    features: *const *const Feature,
) -> Handle {
    if plugin_uri.is_null() || CStr::from_ptr(plugin_uri) != URI || widget.is_null() {
        return ptr::null_mut();
    }
    let Some(plugin) = feature(features, INSTANCE_ACCESS).and_then(|p| (p as *const Plugin).as_ref()) else {
        eprintln!("Modometer: the host doesn't give its editor access to the plugin (instance-access)");
        return ptr::null_mut();
    };
    let Some(parent) = feature(features, UI_PARENT).filter(|&p| NonZeroU32::new(p as usize as u32).is_some()) else {
        eprintln!("Modometer: the host gives its editor no window to open in (ui:parent)");
        return ptr::null_mut();
    };
    stay_loaded();
    let scale = scale_factor(features);
    let (w, h) = plugin.shared.editor_size();
    let (w, h) = ((w * scale).round().max(1.0), (h * scale).round().max(1.0));
    let Some((window, id)) = open(&plugin.shared, &Parent(parent as usize as u64), w as u32, h as u32, scale) else {
        eprintln!("Modometer: couldn't open the editor");
        return ptr::null_mut();
    };
    let _ = window.show();
    *widget = id as usize as *mut c_void;
    if let Some(resize) = feature(features, UI_RESIZE).and_then(|r| (r as *const UiResize).as_ref()) {
        (resize.ui_resize)(resize.handle, w as c_int, h as c_int);
    }
    Box::into_raw(Box::new(Ui { window })) as Handle
}

unsafe extern "C" fn cleanup(handle: Handle) {
    drop(Box::from_raw(handle as *mut Ui));
}

/// There are no control ports to hear about.
unsafe extern "C" fn port_event(_: Handle, _port: u32, _size: u32, _format: u32, _buffer: *const c_void) {}

/// The host resized the editor.
unsafe extern "C" fn resize(handle: *mut c_void, w: c_int, h: c_int) -> c_int {
    let Some(ui) = (handle as *const Ui).as_ref() else { return 1 };
    let size = baseview::dpi::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32);
    ui.window.resize(size).is_err() as c_int
}

struct Extension(UiResize);
unsafe impl Sync for Extension {}

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    static RESIZE: Extension = Extension(UiResize { handle: ptr::null_mut(), ui_resize: resize });
    if !uri.is_null() && CStr::from_ptr(uri) == UI_RESIZE {
        &RESIZE.0 as *const UiResize as *const c_void
    } else {
        ptr::null()
    }
}

pub static DESCRIPTOR: UiDescriptor =
    UiDescriptor { uri: UI_URI.as_ptr(), instantiate, cleanup, port_event: Some(port_event), extension_data: Some(extension_data) };
