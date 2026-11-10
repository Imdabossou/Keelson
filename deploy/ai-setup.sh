#!/bin/sh
# Sets up Ask Keelson's model engine for this machine's graphics card. Run it from the Keelson folder:
#   sh deploy/ai-setup.sh           look, and write what it found into .env
#   sh deploy/ai-setup.sh --check   only look
# It picks the NVIDIA engine (CUDA) or the AMD and Intel one (Vulkan), and checks the card has the memory to hold the
# whole model, because Keelson never runs it on the processor. Then: docker compose up -d
set -eu

NEED_MB=7000   # the model and its working space take about 5.6 GB; this leaves room for the desktop on the same card
CHECK=0
[ "${1:-}" = "--check" ] && CHECK=1

kind=""
name=""
mb=0

if command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi -L >/dev/null 2>&1; then
    # The NVIDIA card with the most memory.
    line=$(nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits | sort -t, -k2 -n -r | head -n 1)
    name=$(echo "$line" | cut -d, -f1)
    mb=$(echo "$line" | cut -d, -f2 | tr -d ' ')
    kind=ai-nvidia
    if ! docker info 2>/dev/null | grep -qi nvidia; then
        echo "Found $name, but Docker can't use it yet. Install the NVIDIA Container Toolkit, restart Docker, and run this again:"
        echo "  https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html"
        exit 1
    fi
elif ls /dev/dri/renderD* >/dev/null 2>&1; then
    kind=ai
    # AMD cards say how much memory they have. With more than one, the engine uses the discrete card, which has the most.
    for d in /sys/class/drm/card*/device; do
        [ -r "$d/mem_info_vram_total" ] || continue
        v=$(( $(cat "$d/mem_info_vram_total") / 1048576 ))
        if [ "$v" -gt "$mb" ]; then
            mb=$v
            name=$( (command -v lspci >/dev/null && lspci -s "$(basename "$(readlink -f "$d")")" | sed 's/^.*controller: //; s/ (rev [0-9a-f]*)$//') || echo "AMD graphics")
        fi
    done
    [ -n "$name" ] || name="a Vulkan graphics card"
else
    echo "No graphics card found that the engine can use. Ask Keelson needs one: it never runs the model on the processor."
    exit 1
fi

if [ "$mb" -gt 0 ]; then
    echo "Found $name with $(( (mb + 512) / 1024 )) GB of memory, using the $( [ "$kind" = ai-nvidia ] && echo NVIDIA CUDA || echo Vulkan ) engine."
    if [ "$mb" -lt "$NEED_MB" ]; then
        echo "That isn't enough to hold the model, which needs a card with 8 GB. Ask Keelson can't run on this machine."
        exit 1
    fi
else
    echo "Found $name, using the Vulkan engine. It doesn't say how much memory it has: the model needs 8 GB, and the"
    echo "engine refuses to start it rather than run it on the processor if it doesn't fit."
fi

[ "$CHECK" = 1 ] && exit 0
[ -f .env ] || { echo "There is no .env here. Copy .env.example to .env first."; exit 1; }

set_value() {
    if grep -q "^$1=" .env; then
        sed -i "s|^$1=.*|$1=$2|" .env
    else
        printf '%s=%s\n' "$1" "$2" >> .env
    fi
}
key=$(sed -n 's/^AI_KEY=//p' .env | head -n 1)
[ -n "$key" ] || key=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
set_value COMPOSE_PROFILES "$kind"
set_value AI_URL "http://ai:8080"
set_value AI_KEY "$key"
echo "Written to .env. Now run: docker compose up -d"
echo "Then in Keelson: Administration, Assistant, download the model and switch it on."
