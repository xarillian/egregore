#!/usr/bin/env bash
# Builds chorus-embed against chorus-llm and fetches its embedding model, so memory search can match by meaning.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHORUS="${CHORUS_LLM:-$HOME/dev/chorus-llm}"
MODELS="$HOME/.cache/agents/models"
MODEL="embeddinggemma-2-Q8_0.gguf"

if [ ! -d "$CHORUS" ]; then
    git clone --recursive https://github.com/xarillian/chorus-llm.git "$CHORUS"
fi

case "$(uname -s)" in
    Darwin)
        (cd "$CHORUS" && scons target=template_release use_metal=yes)
        cc -O2 -std=c11 -D_GNU_SOURCE -Wall -Wextra -I"$CHORUS/include" "$HERE/chorus-embed.c" \
            -L"$CHORUS/bin" -lchorus_c -o "$HERE/chorus-embed"
        # libchorus_c names itself bin/libchorus_c.dylib, relative to wherever the caller runs.
        install_name_tool -change bin/libchorus_c.dylib "$CHORUS/bin/libchorus_c.dylib" "$HERE/chorus-embed"
        ;;
    *)
        (cd "$CHORUS" && scons target=template_release use_vulkan=yes)
        cc -O2 -std=c11 -D_GNU_SOURCE -Wall -Wextra -I"$CHORUS/include" "$HERE/chorus-embed.c" \
            -L"$CHORUS/bin" -lchorus_c -Wl,-rpath,"$CHORUS/bin" -o "$HERE/chorus-embed"
        ;;
esac

if [ ! -f "$MODELS/$MODEL" ]; then
    mkdir -p "$MODELS"
    curl -fSL -o "$MODELS/$MODEL.partial" "https://huggingface.co/ggml-org/embeddinggemma-2-GGUF/resolve/main/$MODEL"
    mv "$MODELS/$MODEL.partial" "$MODELS/$MODEL"
fi
