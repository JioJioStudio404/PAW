// UniFFI cdylib for mobile platforms (Android/iOS).
//
// This crate builds as cdylib/staticlib and provides the FFI bridge.
// All business logic and UniFFI scaffolding live in `jiojiopaw-core`
// (with `uniffi` feature enabled). This crate just links them into
// a shared library that uniffi-bindgen can consume.
//
// Adding a new platform? Create a new crate under core/ffi/ that depends
// on jiojiopaw-core and uses the appropriate FFI framework.

// Re-export everything from jiojiopaw-core so the linker includes
// the FFI scaffolding symbols in the final shared library.
pub use jiojiopaw_core::*;
