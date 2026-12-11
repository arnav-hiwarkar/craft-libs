# craft-av1enc

Clean-room, pure-Rust AV1 encoder for MP4 / WebM export (layer L0, `std` only,
no `unsafe`, builds for `wasm32-unknown-unknown`).

## Large frame fallback

The optional `av1-large-encode` feature exposes `LargeEncoder`, a tiled rav1e-backed encoder for
8-bit 4:2:0 frames up to 8192 samples per side. The clean-room `Encoder` codes pictures up to the
level 6 limits in tiles itself (see Tiles below); `LargeEncoder` is the rav1e-backed alternative. It supports constant
quantizer rate control. `push` returns packets available so far, which can be empty while frames
are buffered; `finish` returns delayed packets. Each packet includes its input frame number for
matching durations. The fallback is native only; the clean-room encoder remains available without
the feature and supports 8- and 10-bit input.

## What is implemented

- **Stream**: Main profile (`seq_profile` 0), 4:2:0, 8 or 10 bit, the configured colour description (BT.709 by default),
  limited or full range. Sequence header with one operating point; `seq_level_idx` given or the
  lowest Annex A level whose MaxPicSize / MaxH/VSize / MaxDisplayRate (and, in bitrate mode, Main
  tier MaxBitrate) fit. Order hints, film grain, superres, CDEF, loop restoration, intra edge
  filter, filter intra, inter-intra, masked / distance compound, warped motion and dual filter
  are disabled in the sequence header.
- **Packets**: one temporal unit per frame as stored in MP4 / Matroska samples: OBUs with size
  fields, no temporal delimiter; key frames start with the sequence header OBU, followed by one
  `OBU_FRAME` (frame header + tile group). Every frame is shown, in input order.
  `Encoder::av1c()` returns the `AV1CodecConfigurationRecord` (also the WebM `CodecPrivate`).
- **Frames**: a `KEY_FRAME` every `keyint` frames, `INTER_FRAME`s otherwise. Inter frames use
  slot 0 (the previous reconstruction) for all seven references and refresh slot 0 only, so
  `LAST_FRAME` is always the previous frame. CDFs adapt per symbol and are saved at the end of
  every frame; inter frames load them from `LAST_FRAME` (`primary_ref_frame` = 0).
  `TX_MODE_LARGEST`, `reduced_tx_set`, no segmentation, no delta q / lf.
- **Deblocking**: the normative loop filter (7.14) runs on the reconstruction; the frame level
  (the same for both luma directions and both chroma planes, no deltas, sharpness 0) is searched
  per frame for the lowest luma error.
- **Tiles**: uniform tile spacing chosen from the picture size and frame rate: one tile while
  the tile limits allow it (4096 samples wide, 4096x2304 samples of area, and Annex A's fixed
  tile rate of 588 251 136 luma samples per second for the largest tile, which first binds above
  level 5.1), at least four from 1920x1080 samples up, more where a picture is too wide, too
  large or too fast. At 30 frames per second 1080p, 4K and 8K get 2x2; 8K at 120 frames per
  second gets 4x2. Each tile
  has its own intra edges, neighbour motion vectors, coefficient and mode contexts and starts
  from the frame's CDFs; the frame keeps tile 0's CDFs (`context_update_tile_id` = 0). Motion
  vectors may point across tile edges into the whole reference, and the loop filter runs over
  the whole frame, across tile edges. With the `threads` feature (native targets) the tiles
  are coded in parallel on rayon's current pool; the bytes are the same on any number of
  workers, and one worker (or no `threads`) codes them one after the other.
- **Entropy coding**: the multi-symbol arithmetic encoder is the exact inverse of the spec's symbol
  decoder (8.2), including the exit process padding; CDF adaptation as in 8.2.6.
- **Partitions**: 64x64 superblocks, `PARTITION_NONE` / `PARTITION_SPLIT` down to 8x8 chosen by
  a rate-distortion cost (SSE + λ·estimated bits); blocks crossing the frame edge are split as
  the syntax requires. 64x64 blocks are only used as inter skip blocks.
- **Intra**: DC, V, H, Paeth, smooth, smooth-V, smooth-H for luma and chroma,
  ranked by SATD with a rate-distortion choice among the best three; the spec's edge preparation
  and above-right / below-left availability.
- **Inter**: single reference (`LAST_FRAME`), `NEWMV` / `NEARESTMV` / `NEARMV` / `GLOBALMV`
  chosen from the spec's motion vector prediction stack (7.10.2, mirrored exactly); motion search
  from neighbour / co-located / parent candidates, a whole-sample diamond search and half- then
  quarter-sample refinement (`allow_high_precision_mv` = 0); the normative 8-tap `EIGHTTAP`
  prediction for luma and chroma; skip blocks; per-block intra / inter choice.
- **Static blocks** (`Encoder::set_static_skip`, on by default): an inter frame compares its
  source with the source of the reference, per 8x8 block in all planes. A block that is static
  all through is coded as a zero-motion (`GLOBALMV`) skip block, a copy of the reference, with no
  search; a change re-enables the full decision for its blocks. `Encoder::static_skipped_samples`
  counts the luma samples coded this way. The loop filter still runs on their block edges (AV1
  filters block edges of skip blocks too), so encoder and decoder stay identical.
- **Residual**: one transform per plane and block (4x4 ... 32x32): for intra luma `DCT_DCT` or
  the mode's preferred `ADST` combination (rate-distortion choice over the two best modes), the
  mode-dependent type for intra chroma, `DCT_DCT` for inter blocks; dead-zone quantisation with the
  spec's `Dc_Qlookup` / `Ac_Qlookup`; the normative dequantisation and inverse transforms in the
  reconstruction loop; full coefficient coding (all_zero, tx type, eob_pt, eob_extra,
  coeff_base_eob, coeff_base, coeff_br, dc_sign, Golomb) with the exact contexts.
- **Rate control**: `ConstantQ(base_q_idx)`; `Bitrate { kbps }` adapts `base_q_idx` per frame
  towards the average target (key frames get a lower quantizer and a larger share of the budget of
  their group of `keyint` frames, the inter frames the rest; the first key frame is searched in a
  few passes, a later key frame that misses its budget by more than 19 % is coded again; the
  deviation from the budget is paid back over 16 frames).

## Limits

- Pictures up to the level 6 limits: 16384 samples wide, 8704 high, 35 651 584 samples.
- No CDEF or loop restoration, no compound prediction, no rectangular or 4xN blocks, no
  directional intra modes other than V / H, no CfL or palette, no transform-size splits, so
  compression is below mature encoders.
- 4:2:0 only (Main profile), no 12 bit.

## Specification and provenance

Implemented from the **AV1 Bitstream & Decoding Process Specification, version 1.0.0 with
Errata 1** (AOMediaCodec, 2019) and the **AV1 Codec ISO Media File Format Binding** (v1.2.0) for `av1C`.

The constant tables (default CDFs, scan orders, quantizer lookup tables, interpolation filter
taps, smooth weights, block / transform size tables, ...) and the processes the encoder must
reproduce (inverse transforms, intra and inter prediction rounding, context derivations,
motion vector prediction) are derived directly from the normative AV1 specification.
No source of libaom, dav1d, rav1e, SVT-AV1, or ffmpeg was consulted.
