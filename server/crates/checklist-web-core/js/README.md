# Take preview

Use the same initialized `checklist_web_core.js` module as the rest of the page. Put the player beside it when packaging. The player makes no requests. The caller supplies verified bytes and owns the decision to release or replace a card.

## Display rules

Call `mediaDisplay` from the Wasm bindings on a projected review row (with NFC-normalized display filenames). Native callers pass the equivalent JSON to `checklist_web_core::media_rules::display`. Both JSON APIs return JSON text. Use `parseMp4Meta(bytes)` to parse H.264 MP4 metadata once without copying `mdat` payloads into Wasm linear memory.

- Keep the server's order in `originals`. Each file has a `filename`, optional one-based `candidate`, optional `reference` with `place` and `label`, and optional `take`. Omit `take` when the layout has no primary slot. Keep `false` distinct from an absent value.
- Supply `review.candidates` even when a candidate has no picture. Without `review`, older rows retain filename labels.
- An adapter may mark a supported visual original with `host_supported: true` or pass the current `failure` as `transfer`, `interrupted`, `decode`, `unsupported` or `autoplay`.
- The result includes `main` and `others` pieces, each with a zero-based original `index`, `label`, `kind` and `reason`. A null index reserves the missing primary's place. Show refusals in place. `rest` contains indices for the details list. Top-level `reason` distinguishes missing access from an empty list.
- Optional `metadata` supplies character, animation_label, direction and take for the card label. The fallback is `title`. For `frame_rate`, an in-range item field selected by `layout.frame_rate_field_id` (default `frame_rate`) precedes the layout setting. A projected `review.frame_rate` also precedes `native_rate`. Without a known rate the result is null. Supply the clip rate before starting playback.

## Playback

```js
const player = await createTakePlayer([
  {canvas: newCanvas, filename: newName, bytes: newBytes},
  {canvas: oldCanvas, filename: oldName, bytes: oldBytes},
], {rate: display.frame_rate, hostFrameFallback});
player.play();
```

Use one or two canvases sized in backing pixels and a rate from 1 to 240. Pass each verified original as a Uint8Array. Both clips start paused at zero and loop independently by frame count on the same clock. `pause()` freezes both, `seek(index)` changes their zero-based frame, and `reset()` pauses at zero. Call `dispose()` on removal, access loss or replacement. If a load completes after its card went away, dispose of its result immediately.

The optional async `hostFrameFallback(clip, error)` returns same-size RGBA ImageData frames in presentation order. Reject if decoding is unavailable. The adapter owns any host or video-element resources. A failed pair rejects the load and closes the successful side. Each clip is limited to 240 frames, 4,096 pixels per dimension and 128 MiB of RGBA8 pixels (128 frames at 512 × 512, over five seconds at 24 fps). A pair can cache up to 256 MiB of pixels. Decoder surfaces, one drawing surface shared by all players, and browser overhead are additional. The host adapter should enforce the same bounds before it allocates its own frames.

Native `checklist_web_core::mp4::parse` and Wasm `parse_mp4_h264` take the whole MP4. The latter returns JSON text. The first video track must have one AVC description. The parser accepts non-fragmented files with an identity track matrix and at most one normal-speed, full-span edit. Non-identity matrices return `UnsupportedTransform`. Trims, hidden pre-roll and multi-segment edits return `UnsupportedEdit`. Both errors reach the fallback. B-frame compensation can produce a negative DTS while the first presentation stays at zero. It returns avcC bytes, dimensions, timescale, duration and samples in decode order. Use offset and size to slice the original. DTS and PTS are signed microseconds and can differ on reordered video.

## Test

From the server directory, build with `cargo build --locked --release -p checklist-web-core --target wasm32-unknown-unknown`. Inside a Fleet task, run the following commands with the pinned wasm-bindgen CLI, Playwright, Chromium, ffmpeg and ffprobe available.

```sh
export WASM_DIR="$TMPDIR/bindings"
wasm-bindgen --target web --no-typescript --out-dir "$WASM_DIR" \
  target/wasm32-unknown-unknown/release/checklist_web_core.wasm
node --test crates/checklist-web-core/js/webcodecs-player.test.mjs
```

Set `CHECKLIST_BROWSER` to the full Chromium executable if needed. Set `CHECKLIST_TAKE_FIXTURES` to a directory containing the original marked new.mp4 and old.mp4 probes for both the browser test and `cargo test -p checklist-web-core`. Without that variable the browser test generates marked clips in scratch and the native suite uses its structural fixtures.

Set `CHECKLIST_REVIEW_CLIPS` to the review fixture directory to check rot90.mp4, trimstart.mp4, trimend.mp4, trimboth.mp4, plain24.mp4 and vfr.mp4 in native Rust and Chromium. The standalone tests also generate their own long clip and test both cache limits.
