// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! Drives the plugin through its VST3 interfaces, as a host would.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper, Interface};

struct Events(Vec<Event>);

impl Class for Events {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> i32 {
        self.0.len() as i32
    }
    unsafe fn getEvent(&self, index: i32, e: *mut Event) -> tresult {
        match self.0.get(index as usize) {
            Some(ev) => {
                *e = *ev;
                kResultOk
            }
            None => kInvalidArgument,
        }
    }
    unsafe fn addEvent(&self, _e: *mut Event) -> tresult {
        kResultFalse
    }
}

#[derive(Default)]
struct Stream {
    data: RefCell<Vec<u8>>,
    pos: RefCell<usize>,
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, n: int32, read: *mut int32) -> tresult {
        let data = self.data.borrow();
        let mut pos = self.pos.borrow_mut();
        let k = (n as usize).min(data.len() - *pos);
        ptr::copy_nonoverlapping(data[*pos..].as_ptr(), buffer as *mut u8, k);
        *pos += k;
        if !read.is_null() {
            *read = k as i32;
        }
        kResultOk
    }
    unsafe fn write(&self, buffer: *mut c_void, n: int32, written: *mut int32) -> tresult {
        self.data.borrow_mut().extend_from_slice(std::slice::from_raw_parts(buffer as *const u8, n as usize));
        if !written.is_null() {
            *written = n;
        }
        kResultOk
    }
    unsafe fn seek(&self, pos: int64, _mode: int32, result: *mut int64) -> tresult {
        *self.pos.borrow_mut() = pos as usize;
        if !result.is_null() {
            *result = pos;
        }
        kResultOk
    }
    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        *pos = *self.pos.borrow() as i64;
        kResultOk
    }
}

/// Counts the host being told to read the MIDI mapping again.
#[derive(Default)]
struct Handler {
    remapped: Cell<u32>,
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn performEdit(&self, _id: ParamID, _value: ParamValue) -> tresult {
        kResultOk
    }
    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        assert_eq!(flags, RestartFlags_::kMidiCCAssignmentChanged);
        self.remapped.set(self.remapped.get() + 1);
        kResultOk
    }
}

fn note_on(pitch: i16, velocity: f32) -> Event {
    let mut e: Event = unsafe { std::mem::zeroed() };
    e.r#type = Event_::EventTypes_::kNoteOnEvent as u16;
    e.__field0.noteOn = NoteOnEvent { channel: 0, pitch, tuning: 0.0, velocity, length: 0, noteId: -1 };
    e
}

fn note_off(pitch: i16) -> Event {
    let mut e: Event = unsafe { std::mem::zeroed() };
    e.r#type = Event_::EventTypes_::kNoteOffEvent as u16;
    e.__field0.noteOff = NoteOffEvent { channel: 0, pitch, velocity: 0.0, noteId: -1, tuning: 0.0 };
    e
}

unsafe fn create(factory: &ComPtr<IPluginFactory>) -> ComPtr<IComponent> {
    let cid = modometer::vst3::Modometer::CID;
    let mut obj = ptr::null_mut();
    let r = factory.createInstance(cid.as_ptr(), IComponent::IID.as_ptr() as FIDString, &mut obj);
    assert_eq!(r, kResultOk);
    ComPtr::from_raw(obj as *mut IComponent).unwrap()
}

#[test]
fn host_round_trip() {
    let dir = std::env::temp_dir().join(format!("modometer-host-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::env::set_var("MODOMETER_DATA_DIR", &dir);

    unsafe {
        let factory = ComPtr::from_raw(modometer::vst3::GetPluginFactory()).unwrap();
        let mut info: PFactoryInfo = std::mem::zeroed();
        assert_eq!(factory.getFactoryInfo(&mut info), kResultOk);
        let vendor = std::ffi::CStr::from_ptr(info.vendor.as_ptr()).to_str().unwrap().to_string();
        assert_eq!(vendor, "Lunar Magma");
        assert_eq!(factory.countClasses(), 1);
        let f2 = factory.cast::<IPluginFactory2>().unwrap();
        let mut ci2: PClassInfo2 = std::mem::zeroed();
        assert_eq!(f2.getClassInfo2(0, &mut ci2), kResultOk);
        assert_eq!(std::ffi::CStr::from_ptr(ci2.name.as_ptr()).to_str().unwrap(), "Modometer");

        let component = create(&factory);
        assert_eq!(component.initialize(ptr::null_mut()), kResultOk);
        let processor = component.cast::<IAudioProcessor>().unwrap();
        let controller = component.cast::<IEditController>().unwrap();
        assert_eq!(component.getBusCount(MediaTypes_::kEvent as i32, BusDirections_::kInput as i32), 1);
        assert_eq!(component.getBusCount(MediaTypes_::kEvent as i32, BusDirections_::kOutput as i32), 0);
        // One parameter, the hi-hat pedal, mapped from MIDI only when the profile reads it.
        assert_eq!(controller.getParameterCount(), 1);
        let mapping = component.cast::<IMidiMapping>().unwrap();
        let mut id = 99;
        assert_eq!(mapping.getMidiControllerAssignment(0, 0, 4, &mut id), kResultFalse);

        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: 64,
            sampleRate: 48000.0,
        };
        assert_eq!(processor.setupProcessing(&mut setup), kResultOk);
        assert_eq!(component.setActive(1), kResultOk);
        assert_eq!(processor.setProcessing(1), kResultOk);

        // Three real hits, one velocity-0 note-on (a note-off), a note-off, and a double trigger
        // of 42 (1 ms later, inside the default 30 ms retrigger guard).
        let mut retrigger = note_on(42, 0.1);
        retrigger.sampleOffset = 48;
        let events = ComWrapper::new(Events(vec![
            note_on(36, 1.0),
            note_on(38, 0.5),
            note_on(38, 0.0),
            note_off(36),
            note_on(42, 0.25),
            retrigger,
        ]));
        let events = events.to_com_ptr::<IEventList>().unwrap();

        let mut in_l: Vec<f32> = (0..64).map(|i| i as f32 * 0.01).collect();
        let mut in_r: Vec<f32> = (0..64).map(|i| -(i as f32) * 0.02).collect();
        let (mut out_l, mut out_r) = (vec![9.0f32; 64], vec![9.0f32; 64]);
        let mut in_ptrs = [in_l.as_mut_ptr(), in_r.as_mut_ptr()];
        let mut out_ptrs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
        let mut inputs = AudioBusBuffers { numChannels: 2, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: in_ptrs.as_mut_ptr() } };
        let mut outputs = AudioBusBuffers { numChannels: 2, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: out_ptrs.as_mut_ptr() } };
        // The host's transport plays at 128 BPM.
        let mut context: ProcessContext = std::mem::zeroed();
        context.state = ProcessContext_::StatesAndFlags_::kPlaying | ProcessContext_::StatesAndFlags_::kTempoValid;
        context.tempo = 128.0;
        let mut data = ProcessData {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            numSamples: 64,
            numInputs: 1,
            numOutputs: 1,
            inputs: &mut inputs,
            outputs: &mut outputs,
            inputParameterChanges: ptr::null_mut(),
            outputParameterChanges: ptr::null_mut(),
            inputEvents: events.as_ptr(),
            outputEvents: ptr::null_mut(),
            processContext: &mut context,
        };
        assert_eq!(processor.process(&mut data), kResultOk);
        assert_eq!(out_l, in_l, "audio must pass through unchanged");
        assert_eq!(out_r, in_r);
        // Without an input there's nothing to pass through: silence, not what's left in the buffers.
        (data.numInputs, data.inputs, data.inputEvents) = (0, ptr::null_mut(), ptr::null_mut());
        assert_eq!(processor.process(&mut data), kResultOk);
        assert_eq!((&out_l, &out_r), (&vec![0.0; 64], &vec![0.0; 64]));

        // State: profile name round trip.
        let stream = ComWrapper::new(Stream::default()).to_com_ptr::<IBStream>().unwrap();
        assert_eq!(component.getState(stream.as_ptr()), kResultOk);

        assert_eq!(processor.setProcessing(0), kResultOk);
        assert_eq!(component.setActive(0), kResultOk);
        assert_eq!(component.terminate(), kResultOk);
        drop((processor, controller, component));

        let store = modometer::store::Store::new(dir.clone());
        let mut all = modometer::store::MinuteCounts::default();
        for m in store.months("Default") {
            store.scan_month("Default", m, true, |l| all.merge(&l.counts));
        }
        assert_eq!(all.total, 3);
        let nonzero = |a: &[u32; 128]| a.iter().enumerate().filter(|(_, &n)| n > 0).map(|(i, &n)| (i, n)).collect::<Vec<_>>();
        assert_eq!(nonzero(&all.notes), vec![(36, 1), (38, 1), (42, 1)]);
        assert_eq!(nonzero(&all.vels), vec![(32, 1), (64, 1), (127, 1)]);
        assert_eq!(all.detail.host_tempo.iter().collect::<Vec<_>>(), vec![(&128, &3)]);

        // A second instance restores the profile from the saved state. This profile reads the
        // hi-hat pedal.
        store.create_profile("Drums").unwrap();
        std::fs::write(store.profile_dir("Drums").join("settings.txt"), "hihat-pedal-cc 4\n").unwrap();
        let component = create(&factory);
        component.initialize(ptr::null_mut());
        let handler = ComWrapper::new(Handler::default());
        let handler_ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();
        assert_eq!(component.cast::<IEditController>().unwrap().setComponentHandler(handler_ptr.as_ptr()), kResultOk);
        let s2 = ComWrapper::new(Stream::default());
        *s2.data.borrow_mut() = b"MODOMETER1\nDrums\n".to_vec();
        let s2 = s2.to_com_ptr::<IBStream>().unwrap();
        assert_eq!(component.setState(s2.as_ptr()), kResultOk);
        assert_eq!(handler.remapped.get(), 1, "the host must hear that this profile reads the pedal");
        let out = ComWrapper::new(Stream::default());
        let out_ptr = out.to_com_ptr::<IBStream>().unwrap();
        component.getState(out_ptr.as_ptr());
        assert_eq!(out.data.borrow().as_slice(), b"MODOMETER1\nDrums\n");
        let mapping = component.cast::<IMidiMapping>().unwrap();
        let mut id = 99;
        assert_eq!(mapping.getMidiControllerAssignment(0, 9, 4, &mut id), kResultTrue);
        assert_eq!(id, 1);
        assert_eq!(mapping.getMidiControllerAssignment(0, 9, 7, &mut id), kResultFalse);
        drop(mapping);

        // The editor's size is kept with the state too.
        let s3 = ComWrapper::new(Stream::default());
        *s3.data.borrow_mut() = b"MODOMETER1\nDrums\nzoom 1.500\n".to_vec();
        let s3 = s3.to_com_ptr::<IBStream>().unwrap();
        assert_eq!(component.setState(s3.as_ptr()), kResultOk);
        let out = ComWrapper::new(Stream::default());
        let out_ptr = out.to_com_ptr::<IBStream>().unwrap();
        component.getState(out_ptr.as_ptr());
        assert_eq!(out.data.borrow().as_slice(), b"MODOMETER1\nDrums\nzoom 1.500\n");
        let controller = component.cast::<IEditController>().unwrap();
        let view = ComPtr::from_raw(controller.createView(c"editor".as_ptr())).unwrap();
        assert_eq!(view.canResize(), kResultTrue);
        let mut rect: ViewRect = std::mem::zeroed();
        assert_eq!(view.getSize(&mut rect), kResultOk);
        assert_eq!((rect.right, rect.bottom), (1200, 675));
        // Any shape goes, each side within limits (0.75x to 3x of 800 x 450).
        for ((w, h), want) in [
            ((1600, 675), (1600, 675)),
            ((1200, 900), (1200, 900)),
            ((760, 500), (760, 500)),
            ((2000, 700), (2000, 700)),
            ((100, 100), (600, 338)),
            ((3000, 2000), (2400, 1350)),
        ] {
            let mut r = ViewRect { left: 0, top: 0, right: w, bottom: h };
            assert_eq!(view.checkSizeConstraint(&mut r), kResultTrue);
            assert_eq!((r.right, r.bottom), want);
        }
        // The host settles on a size of another shape: it's kept with the state, after a zoom for
        // older versions.
        let mut r = ViewRect { left: 0, top: 0, right: 1000, bottom: 600 };
        assert_eq!(view.onSize(&mut r), kResultOk);
        let mut rect: ViewRect = std::mem::zeroed();
        view.getSize(&mut rect);
        assert_eq!((rect.right, rect.bottom), (1000, 600));
        let out = ComWrapper::new(Stream::default());
        let out_ptr = out.to_com_ptr::<IBStream>().unwrap();
        component.getState(out_ptr.as_ptr());
        assert_eq!(out.data.borrow().as_slice(), b"MODOMETER1\nDrums\nzoom 1.250\nsize 1000 600\n");
        let s4 = ComWrapper::new(Stream::default());
        *s4.data.borrow_mut() = b"MODOMETER1\nDrums\nzoom 1.000\nsize 900 700\n".to_vec();
        let s4 = s4.to_com_ptr::<IBStream>().unwrap();
        assert_eq!(component.setState(s4.as_ptr()), kResultOk);
        view.getSize(&mut rect);
        assert_eq!((rect.right, rect.bottom), (900, 700));
        drop((view, controller));
        component.terminate();

        // An audio profile logs the seconds a signal comes in (and ignores MIDI). At 1 kHz, 3 s
        // of signal then 6 s of silence: 3 s played plus the 4 s it takes to call it a pause.
        store.create_profile("Bass").unwrap();
        std::fs::write(store.profile_dir("Bass").join("settings.txt"), "type audio\n").unwrap();
        let component = create(&factory);
        component.initialize(ptr::null_mut());
        let s5 = ComWrapper::new(Stream::default());
        *s5.data.borrow_mut() = b"MODOMETER1\nBass\n".to_vec();
        let s5 = s5.to_com_ptr::<IBStream>().unwrap();
        assert_eq!(component.setState(s5.as_ptr()), kResultOk);
        let processor = component.cast::<IAudioProcessor>().unwrap();
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: 100,
            sampleRate: 1000.0,
        };
        assert_eq!(processor.setupProcessing(&mut setup), kResultOk);
        component.setActive(1);
        processor.setProcessing(1);
        let events = ComWrapper::new(Events(vec![note_on(60, 0.8)])).to_com_ptr::<IEventList>().unwrap();
        for block in 0..90 {
            let level = if block < 30 { 0.25 } else { 0.0 };
            let mut in_l = vec![level; 100];
            let mut in_r = vec![-level; 100];
            let (mut out_l, mut out_r) = (vec![0.0f32; 100], vec![0.0f32; 100]);
            let mut in_ptrs = [in_l.as_mut_ptr(), in_r.as_mut_ptr()];
            let mut out_ptrs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
            let mut inputs = AudioBusBuffers { numChannels: 2, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: in_ptrs.as_mut_ptr() } };
            let mut outputs = AudioBusBuffers { numChannels: 2, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: out_ptrs.as_mut_ptr() } };
            let mut data = ProcessData {
                processMode: ProcessModes_::kRealtime as i32,
                symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
                numSamples: 100,
                numInputs: 1,
                numOutputs: 1,
                inputs: &mut inputs,
                outputs: &mut outputs,
                inputParameterChanges: ptr::null_mut(),
                outputParameterChanges: ptr::null_mut(),
                inputEvents: if block == 0 { events.as_ptr() } else { ptr::null_mut() },
                outputEvents: ptr::null_mut(),
                processContext: ptr::null_mut(),
            };
            assert_eq!(processor.process(&mut data), kResultOk);
            assert_eq!(out_l, in_l, "audio must pass through unchanged");
        }
        processor.setProcessing(0);
        component.setActive(0);
        component.terminate();
        drop((processor, component));
        let mut total = 0;
        let mut notes = 0;
        for m in store.months("Bass") {
            store.scan_month("Bass", m, true, |l| {
                total += l.total;
                notes += l.counts.notes.iter().sum::<u32>();
            });
        }
        assert_eq!((total, notes), (7, 0));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
