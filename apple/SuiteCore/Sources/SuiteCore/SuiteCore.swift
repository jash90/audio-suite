// The hand-written part of SuiteCore. The rest of the module is the
// UniFFI-generated `Generated/<variant>/suite_ffi.swift` (not committed; see
// Package.swift).

// The realtime render entry point, for the app's AVAudioSourceNode block:
//     suite_ffi_render(renderer.renderHandle(), left, right, frameCount)
// It is a plain C function (include/suite_ffi_render.h in crates/suite-ffi),
// so `import SuiteCore` is enough to call it.
@_exported import SuiteFFIRender
