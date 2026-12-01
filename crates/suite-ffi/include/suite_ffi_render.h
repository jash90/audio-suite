// Realtime render entry point of suite-ffi, called from the app's audio
// callback (iOS: the AVAudioSourceNode render block). Everything else is in
// the UniFFI bindings; see crates/suite-ffi/src/render.rs.
#ifndef SUITE_FFI_RENDER_H
#define SUITE_FFI_RENDER_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Fills `frames` frames of 48 kHz stereo float audio from the renderer whose
// `Renderer.renderHandle()` is `handle`.
//
// - `left`, `right`: one buffer per channel, `frames` samples each. With
//   `right` NULL, `left` is interleaved stereo of 2 * `frames` samples.
// - Returns `frames`, or 0 when `handle` or `left` is NULL or `frames` is 0
//   (with a NULL handle the buffers are zeroed).
//
// No allocation, no syscalls, never blocks. Keep the `Renderer` object alive
// while the callback may run; calls for one handle must not overlap.
uint32_t suite_ffi_render(uint64_t handle, float *_Nullable left, float *_Nullable right, uint32_t frames);

#ifdef __cplusplus
}
#endif

#endif
