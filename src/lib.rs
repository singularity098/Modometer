// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! Modometer: a VST3 plugin that counts every MIDI note played, per profile, forever.

pub mod analyze;
pub mod kit;
pub mod session;
pub mod stats;
pub mod store;
mod update;
pub mod ui;
pub mod vst3;
