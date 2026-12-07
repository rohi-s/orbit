#!/bin/bash
# Assert the capture path before every orbit-wake start.
#
# These four values are not adjustable by taste — each was chosen by measurement on 2026-09-20 and
# the reasoning is in docs/HUB.md. Repeated here because the mixer is global to the card, so anything
# else that touches it wins until the next start:
#
#   Input Source      Headset Mic   the mic is the 4-pole headset contact. "Headphone Mic" is the
#                                   3-pole retask and reads dead: 0.97x response to speech, while
#                                   still putting out a loud, broadband, convincing-looking noise.
#   Headset Mic Boost 1             the floor jumps 94 -> 1461 between boost 1 and 2.
#                                   SNR 27.8 dB at boost 1, 18.1 dB at boost 2.
#   Capture           20            45 was measured best for SNR in a quiet room, but the room is now
#                                   going from capture 45 to 63.
#
# A warning for anyone measuring this card: after `systemctl stop orbit-wake` releases hw:0,0, a
# capture started within a second or so reads ~35 dB low and looks like a dead input. Wait for the
# input to settle before believing any level you record, or you will diagnose the wrong pin.
set -u
CARD=0
amixer -c "$CARD" sset "Input Source" "Headset Mic" >/dev/null 2>&1
amixer -c "$CARD" sset "Headset Mic Boost" 1        >/dev/null 2>&1
amixer -c "$CARD" sset Capture 28                   >/dev/null 2>&1
amixer -c "$CARD" sset Capture cap                  >/dev/null 2>&1
exit 0
