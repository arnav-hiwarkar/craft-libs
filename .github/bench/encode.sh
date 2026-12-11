#!/usr/bin/env bash
# CCA bench-gate adapter for the 1080p SDR codec input clips.
set -euo pipefail

selector=${0##*/}
if [[ "$selector" =~ ^(footage|motion)-(native|rav1e)-(2|4|10)(-seed)?\.sh$ ]]; then
    fixture=${BASH_REMATCH[1]}
    backend=${BASH_REMATCH[2]}
    export RAYON_NUM_THREADS=${BASH_REMATCH[3]}
    mode=${BASH_REMATCH[4]}
    frames=150
else
    echo "Use a named encoder bench adapter" >&2
    exit 2
fi

case "$BENCH_FORMAT/$backend" in
    hevc/native) feature=hevc-encode; output=output.hevc ;;
    vp9/native) feature=vp9-encode; output=output.ivf ;;
    av1/native) feature=av1-encode; output=output.ivf ;;
    av1/rav1e) feature=av1-large-encode; output=output.ivf ;;
    *) echo "Unknown codec/backend: $BENCH_FORMAT/$backend" >&2; exit 2 ;;
esac

example="${BENCH_FORMAT}_enc_bench"
case "$1" in
    prepare)
        if [[ "$fixture" == motion ]]; then
            bash "$(dirname "$0")/motion.sh" "$BENCH_SHARED/reference"
        else
            # Known toolchains still have their generated checksums verified.
            bash "$BENCH_TOOLS/refset/media.sh" "$BENCH_SHARED/media" --allow-unlocked
            ffmpeg -nostdin -hide_banner -loglevel error \
                -i "$BENCH_SHARED/media/clip1080_sdr709_30p_5s.mp4" -frames:v "$frames" \
                -an -pix_fmt yuv420p -f yuv4mpegpipe "$BENCH_SHARED/reference"
        fi
        ffmpeg -nostdin -hide_banner -loglevel error \
            -i "$BENCH_SHARED/reference" -pix_fmt yuv420p -f rawvideo "$BENCH_SHARED/input.yuv"
        ;;
    build)
        rustup toolchain install 1.95 --profile minimal
        cargo +1.95 build --locked --release --target-dir "$BENCH_BUILD_DIR" \
            -p craft-video --features "$feature,threads" --example "$example"
        ;;
    sample)
        if [[ "$mode" == -seed && "$BENCH_CHECKOUT" -ef "$HEAD_DIR" ]]; then
            export CRAFT_VP9_BENCH_CPU_SEED=1
        fi
        args=("$BENCH_SHARED/input.yuv" 1920 1080 "$frames" "$BENCH_OUTPUT_DIR/$output")
        [[ "$BENCH_FORMAT" != av1 ]] || args+=("$backend")
        exec "$BENCH_BUILD_DIR/release/examples/$example" "${args[@]}"
        ;;
    *) exit 2 ;;
esac
