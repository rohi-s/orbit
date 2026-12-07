// Native tests for the two protocols the node speaks to the outside world: the WLED realtime UDP
// packet format, and the quadrature/button gestures on the front of the box. Build and run:
//
//     cd firmware/orbitmatter/test
//     cc -Wall -Wextra -Werror -I../main -o /tmp/tr test_orbit_protocol.c ../main/orbit_realtime.c ../main/orbit_ui.c && /tmp/tr
//
// Both source files compile here because everything that needs ESP-IDF lives behind
// `#ifdef ESP_PLATFORM` and the host compiler does not define it.
//
// ── Why these two and not the tasks around them ───────────────────────────────────────────────────
//
// A protocol decoder is the classic module that reads correctly and drops frames on hardware. The
// interesting cases are all inputs nobody sends on purpose — a truncated datagram, a sender that
// thinks the strip is longer, a DNRGB start index past the end — and every one of them is invisible
// in review and instant here.
//
// The debounce and quadrature logic is the same shape of problem from the other direction. CLAUDE.md
// records that `android/app/src/test/` exists "because a slider bug read fine and behaved terribly";
// contact bounce and direction reversal are exactly that, and a bench is a slow way to find out.
//
// The numbers the realtime half is checked against are taken from the *sender*, not from this
// implementation: `daemon/src/integration/wled.rs` pushes `PROTO_DRGB` then `HOLD_SECS` then r,g,b per
// LED, and its own unit test asserts `vec![2, HOLD_SECS, 1, 2, 3, 4, 5, 6]` and `2 + 99 * 3 == 299`.

#include <stdio.h>
#include <string.h>

#include "orbit_realtime.h"
#include "orbit_ui.h"

#define LEDS ORBIT_LED_COUNT  // 99
#define CANARY 4              // pixels past the end of the strip, to catch a write that overruns

static int failures;
static int checks;

#define CHECK(cond, ...)                                   \
    do {                                                   \
        checks++;                                          \
        if (!(cond)) {                                     \
            printf("  FAIL %s:%d — ", __func__, __LINE__); \
            printf(__VA_ARGS__);                           \
            printf("\n");                                  \
            failures++;                                    \
        }                                                  \
    } while (0)

// ── Fixtures ──────────────────────────────────────────────────────────────────────────────────────

static orbit_rgb_t frame[LEDS + CANARY];

/// Fill the strip with a recognisable colour and stamp the canaries. Anything that changes a canary
/// wrote past `frame_len`, which on the device would be a buffer overrun into whatever follows.
static void reset_frame(uint8_t v)
{
    for (int i = 0; i < LEDS; i++) {
        frame[i].r = v;
        frame[i].g = v;
        frame[i].b = v;
    }
    for (int i = LEDS; i < LEDS + CANARY; i++) {
        frame[i].r = 0xC0;
        frame[i].g = 0xDE;
        frame[i].b = 0x5A;
    }
}

static int canaries_intact(void)
{
    for (int i = LEDS; i < LEDS + CANARY; i++) {
        if (frame[i].r != 0xC0 || frame[i].g != 0xDE || frame[i].b != 0x5A) return 0;
    }
    return 1;
}

static int pixel_is(int i, uint8_t r, uint8_t g, uint8_t b)
{
    return frame[i].r == r && frame[i].g == g && frame[i].b == b;
}

static uint8_t pkt[ORBIT_RT_BUFFER_SIZE + 8];

// ── The hold window ───────────────────────────────────────────────────────────────────────────────

/// Byte 1 of every packet. The daemon sends 2, and expiring at exactly 2000 ms would flicker the strip
/// back to its own effect on one late datagram — hence the grace.
static void hold_byte_becomes_a_deadline(void)
{
    CHECK(orbit_realtime_hold_ms(2) == 2000u + ORBIT_REALTIME_GRACE_MS,
          "the daemon's HOLD_SECS=2 should be 2000+grace, got %u",
          (unsigned)orbit_realtime_hold_ms(2));
    CHECK(orbit_realtime_hold_ms(0) == ORBIT_REALTIME_GRACE_MS,
          "a zero hold is still given the grace window, got %u",
          (unsigned)orbit_realtime_hold_ms(0));
    CHECK(orbit_realtime_hold_ms(255) == ORBIT_HOLD_INDEFINITE,
          "255 is WLED's 'hold until told otherwise', and HyperHDR uses it");
    // 254 is the largest finite value, and the one that would overflow a 16-bit millisecond count.
    CHECK(orbit_realtime_hold_ms(254) == 254000u + ORBIT_REALTIME_GRACE_MS,
          "254 s must not overflow, got %u", (unsigned)orbit_realtime_hold_ms(254));
}

// ── Degenerate packets ────────────────────────────────────────────────────────────────────────────

/// A zero-length datagram is legal UDP and does arrive — a port scan produces them.
static void a_packet_too_short_to_mean_anything(void)
{
    orbit_rt_frame_t info;
    reset_frame(0x11);

    CHECK(orbit_realtime_decode(NULL, 0, frame, LEDS, &info) == ORBIT_RT_DECODE_TOO_SHORT,
          "a null packet is too short");
    CHECK(orbit_realtime_decode(pkt, 0, frame, LEDS, &info) == ORBIT_RT_DECODE_TOO_SHORT,
          "a zero-length datagram is too short");
    pkt[0] = ORBIT_RT_DRGB;
    CHECK(orbit_realtime_decode(pkt, 1, frame, LEDS, &info) == ORBIT_RT_DECODE_TOO_SHORT,
          "a protocol byte with no hold byte is too short");
    CHECK(info.pixels == 0, "nothing may be written from a short packet");
    CHECK(pixel_is(0, 0x11, 0x11, 0x11), "and the strip must be left exactly as it was");
    CHECK(canaries_intact(), "and nothing may be written past the strip");
}

/// A well-formed header with no body at all. Understood, paints nothing — and the header still has to
/// come back, because that is what keeps the hold window alive.
static void a_header_with_no_pixels(void)
{
    orbit_rt_frame_t info;
    reset_frame(0x22);
    pkt[0] = ORBIT_RT_DRGB;
    pkt[1] = 2;
    CHECK(orbit_realtime_decode(pkt, 2, frame, LEDS, &info) == ORBIT_RT_DECODE_OK,
          "a bodyless DRGB packet is well-formed");
    CHECK(info.pixels == 0, "and writes nothing, got %u", (unsigned)info.pixels);
    CHECK(info.hold_ms == 2000u + ORBIT_REALTIME_GRACE_MS, "but its hold window still counts");
    CHECK(pixel_is(0, 0x22, 0x22, 0x22), "the strip is untouched");
}

/// A caller with nowhere to put pixels still gets the header parsed.
static void a_null_frame_still_parses_the_header(void)
{
    orbit_rt_frame_t info;
    pkt[0] = ORBIT_RT_DRGB;
    pkt[1] = 255;
    memset(&pkt[2], 0x7F, 30);
    CHECK(orbit_realtime_decode(pkt, 32, NULL, LEDS, &info) == ORBIT_RT_DECODE_OK,
          "a null frame buffer must not crash");
    CHECK(info.pixels == 0, "and writes nothing");
    CHECK(info.hold_ms == ORBIT_HOLD_INDEFINITE, "the header is still read");
    CHECK(orbit_realtime_decode(pkt, 32, frame, LEDS, NULL) == ORBIT_RT_DECODE_OK,
          "a null info pointer must not crash either");
}

/// An unrecognised first byte usually means a sender configured for DDP (4048) or E1.31 (5568) is
/// pointed at 21324, which from the sending end looks exactly like a dead strip. It has to be
/// distinguishable from a malformed packet.
static void an_unknown_protocol_is_reported_not_ignored(void)
{
    orbit_rt_frame_t info;
    reset_frame(0x33);
    for (unsigned p = 0; p < 256; p++) {
        if (p == ORBIT_RT_WARLS || p == ORBIT_RT_DRGB || p == ORBIT_RT_DRGBW || p == ORBIT_RT_DNRGB) {
            continue;
        }
        pkt[0] = (uint8_t)p;
        pkt[1] = 2;
        memset(&pkt[2], 0x99, 30);
        if (orbit_realtime_decode(pkt, 32, frame, LEDS, &info) != ORBIT_RT_DECODE_UNKNOWN_PROTO) {
            CHECK(0, "protocol %u should be unknown", p);
            break;
        }
    }
    CHECK(info.proto != 0 || pkt[0] == 0, "the protocol byte is reported back");
    CHECK(info.hold_ms == 2000u + ORBIT_REALTIME_GRACE_MS,
          "the hold byte is parsed even for an unknown protocol");
    CHECK(pixel_is(0, 0x33, 0x33, 0x33), "an unknown protocol must paint nothing");
    // Protocol 0 exists as a value and is not one of ours.
    pkt[0] = 0;
    CHECK(orbit_realtime_decode(pkt, 32, frame, LEDS, &info) == ORBIT_RT_DECODE_UNKNOWN_PROTO,
          "protocol 0 is not one of the four");
}

// ── DRGB, the one the daemon actually sends ───────────────────────────────────────────────────────

/// The exact bytes wled.rs's own unit test asserts.
static void the_daemons_packet_decodes(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    const uint8_t wire[] = { 2, 2, 1, 2, 3, 4, 5, 6 };  // == wled.rs `assert_eq!(buf, vec![...])`
    CHECK(orbit_realtime_decode(wire, sizeof(wire), frame, LEDS, &info) == ORBIT_RT_DECODE_OK,
          "the daemon's own test vector must decode");
    CHECK(info.proto == ORBIT_RT_DRGB, "it is DRGB");
    CHECK(info.pixels == 2, "two pixels, got %u", (unsigned)info.pixels);
    CHECK(info.first == 0 && info.last == 1, "at indices 0 and 1");
    CHECK(info.from_zero, "DRGB always starts at pixel 0");
    CHECK(pixel_is(0, 1, 2, 3), "pixel 0 is r=1 g=2 b=3");
    CHECK(pixel_is(1, 4, 5, 6), "pixel 1 is r=4 g=5 b=6");
    CHECK(pixel_is(2, 0, 0, 0), "pixel 2 was not in the packet and must be untouched");
}

/// 2 + 99 * 3 == 299, the other number wled.rs asserts. This is the whole-strip case and the one that
/// runs fifty times a second in the house.
static void a_full_strip_frame_is_299_bytes(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    pkt[0] = ORBIT_RT_DRGB;
    pkt[1] = 2;
    for (int i = 0; i < LEDS; i++) {
        pkt[2 + i * 3 + 0] = (uint8_t)i;
        pkt[2 + i * 3 + 1] = (uint8_t)(i + 100);
        pkt[2 + i * 3 + 2] = (uint8_t)(255 - i);
    }
    const size_t len = 2 + (size_t)LEDS * 3;
    CHECK(len == 299, "a 99-LED DRGB frame is 299 bytes, got %zu", len);
    CHECK(orbit_realtime_decode(pkt, len, frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "it decodes");
    CHECK(info.pixels == LEDS, "all %d pixels, got %u", LEDS, (unsigned)info.pixels);
    CHECK(info.out_of_range == 0, "and none spilled off the end");
    // **The off-by-one.** The last pixel must be written and the one past it must not.
    CHECK(info.last == LEDS - 1, "the last written index is %d, got %u", LEDS - 1,
          (unsigned)info.last);
    CHECK(pixel_is(LEDS - 1, (uint8_t)(LEDS - 1), (uint8_t)(LEDS - 1 + 100), (uint8_t)(255 - LEDS + 1)),
          "the last pixel carries the last three bytes of the packet");
    CHECK(canaries_intact(), "and nothing was written past it");
}

/// A datagram cut short mid-pixel. Integer division floors, so the partial pixel is discarded rather
/// than assembled out of whatever followed it in the buffer.
static void a_truncated_frame_drops_the_partial_pixel(void)
{
    orbit_rt_frame_t info;
    for (int missing = 1; missing <= 2; missing++) {
        reset_frame(0x44);
        pkt[0] = ORBIT_RT_DRGB;
        pkt[1] = 2;
        for (int i = 0; i < LEDS * 3; i++) pkt[2 + i] = (uint8_t)(i + 1);
        const size_t len = 2 + (size_t)LEDS * 3 - (size_t)missing;
        CHECK(orbit_realtime_decode(pkt, len, frame, LEDS, &info) == ORBIT_RT_DECODE_OK,
              "a truncated frame is still a frame");
        CHECK(info.pixels == LEDS - 1, "%d bytes short should give %d pixels, got %u", missing,
              LEDS - 1, (unsigned)info.pixels);
        CHECK(pixel_is(LEDS - 1, 0x44, 0x44, 0x44),
              "the pixel whose bytes were cut off must keep its old colour");
        CHECK(canaries_intact(), "no overrun");
    }
}

/// A sender that thinks the strip is longer. Clamped to what exists rather than refused: it should
/// light the part that is there.
static void a_frame_longer_than_the_strip_is_clamped(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    const int claimed = 150;
    pkt[0] = ORBIT_RT_DRGB;
    pkt[1] = 2;
    for (int i = 0; i < claimed * 3; i++) pkt[2 + i] = 0x5A;
    CHECK(orbit_realtime_decode(pkt, 2 + (size_t)claimed * 3, frame, LEDS, &info)
              == ORBIT_RT_DECODE_OK,
          "an over-long frame is not an error");
    CHECK(info.pixels == LEDS, "only %d pixels fit, got %u", LEDS, (unsigned)info.pixels);
    CHECK(info.out_of_range == claimed - LEDS, "%d pixels fell off the end, got %u", claimed - LEDS,
          (unsigned)info.out_of_range);
    CHECK(pixel_is(LEDS - 1, 0x5A, 0x5A, 0x5A), "the last real pixel is painted");
    CHECK(canaries_intact(), "**and nothing past it is** — this is the overrun that matters");
}

/// The largest datagram this listener will accept, entirely full of DRGB pixels.
static void the_largest_valid_drgb_packet(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    pkt[0] = ORBIT_RT_DRGB;
    pkt[1] = 2;
    memset(&pkt[2], 0x77, ORBIT_RT_BUFFER_SIZE - 2);
    CHECK(orbit_realtime_decode(pkt, ORBIT_RT_BUFFER_SIZE, frame, LEDS, &info) == ORBIT_RT_DECODE_OK,
          "1472 bytes is the largest single datagram and must decode");
    CHECK(info.pixels == LEDS, "clamped to the strip, got %u", (unsigned)info.pixels);
    CHECK(info.out_of_range == (ORBIT_RT_BUFFER_SIZE - 2) / 3 - LEDS,
          "the rest is counted as out of range, got %u", (unsigned)info.out_of_range);
    CHECK(canaries_intact(), "no overrun on the biggest packet either");
}

// ── DRGBW ─────────────────────────────────────────────────────────────────────────────────────────

/// This strip is WS2812B — plain RGB, no white LED — so W is folded in additively rather than
/// discarded, and the addition has to saturate.
static void drgbw_folds_white_in_and_saturates(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    const uint8_t wire[] = {
        ORBIT_RT_DRGBW, 2,
        10, 20, 30, 5,      // no saturation
        200, 100, 0, 100,   // r saturates at 255, g becomes 200, b becomes 100
        0, 0, 0, 255,       // pure white channel
    };
    CHECK(orbit_realtime_decode(wire, sizeof(wire), frame, LEDS, &info) == ORBIT_RT_DECODE_OK,
          "DRGBW decodes");
    CHECK(info.proto == ORBIT_RT_DRGBW && info.pixels == 3, "three pixels, got %u",
          (unsigned)info.pixels);
    CHECK(pixel_is(0, 15, 25, 35), "W adds to every channel");
    CHECK(pixel_is(1, 255, 200, 100), "and saturates instead of wrapping — 200+100 must not be 44");
    CHECK(pixel_is(2, 255, 255, 255), "a pure W pixel is white");
    CHECK(info.from_zero, "DRGBW starts at pixel 0");
}

/// Four bytes per pixel, so a three-byte tail is a partial pixel.
static void drgbw_truncated_and_clamped(void)
{
    orbit_rt_frame_t info;
    reset_frame(0x66);
    pkt[0] = ORBIT_RT_DRGBW;
    pkt[1] = 2;
    memset(&pkt[2], 0x10, 4 * 5 + 3);  // five whole pixels and three spare bytes
    CHECK(orbit_realtime_decode(pkt, 2 + 4 * 5 + 3, frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.pixels == 5, "the three spare bytes are not a pixel, got %u", (unsigned)info.pixels);
    CHECK(pixel_is(5, 0x66, 0x66, 0x66), "pixel 5 is untouched");

    reset_frame(0);
    memset(&pkt[2], 0x10, 4 * 200);
    CHECK(orbit_realtime_decode(pkt, 2 + 4 * 200, frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.pixels == LEDS && info.out_of_range == 200 - LEDS,
          "clamped to the strip, %u written and %u dropped", (unsigned)info.pixels,
          (unsigned)info.out_of_range);
    CHECK(canaries_intact(), "no overrun");
}

// ── WARLS ─────────────────────────────────────────────────────────────────────────────────────────

/// Sparse: index, r, g, b. Only the named pixels change — which is why the listener has to keep the
/// frame buffer between packets, and why dropping a WARLS packet loses those pixels for good.
static void warls_touches_only_the_pixels_it_names(void)
{
    orbit_rt_frame_t info;
    reset_frame(0x08);
    const uint8_t wire[] = {
        ORBIT_RT_WARLS, 2,
        5,  255, 0, 0,
        98, 0, 255, 0,     // the last pixel on the strip: the off-by-one that must be *included*
        99, 0, 0, 255,     // one past it: must be dropped, not clamped onto pixel 98
        200, 1, 2, 3,      // far off the end
    };
    CHECK(orbit_realtime_decode(wire, sizeof(wire), frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.pixels == 2, "two of the four entries are on the strip, got %u",
          (unsigned)info.pixels);
    CHECK(info.out_of_range == 2, "two are off it, got %u", (unsigned)info.out_of_range);
    CHECK(info.first == 5 && info.last == 98, "the touched range is 5..98, got %u..%u",
          (unsigned)info.first, (unsigned)info.last);
    CHECK(!info.from_zero, "WARLS is sparse, never a whole frame");
    CHECK(pixel_is(5, 255, 0, 0), "pixel 5 was named");
    CHECK(pixel_is(98, 0, 255, 0), "**pixel 98 is on the strip and must be painted**");
    CHECK(pixel_is(4, 0x08, 0x08, 0x08), "pixel 4 was not named and must be left alone");
    CHECK(pixel_is(97, 0x08, 0x08, 0x08), "nor was 97");
    CHECK(canaries_intact(), "and index 99 must not have been clamped onto anything");
}

/// A trailing entry short of its four bytes is discarded whole.
static void warls_truncated_entry_is_dropped(void)
{
    orbit_rt_frame_t info;
    reset_frame(0x09);
    const uint8_t wire[] = { ORBIT_RT_WARLS, 2, 3, 10, 20, 30, 7, 40, 50 };  // second entry is short
    CHECK(orbit_realtime_decode(wire, sizeof(wire), frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.pixels == 1, "only the whole entry counts, got %u", (unsigned)info.pixels);
    CHECK(pixel_is(3, 10, 20, 30), "and it is applied");
    CHECK(pixel_is(7, 0x09, 0x09, 0x09), "the truncated one is not");
}

// ── DNRGB ─────────────────────────────────────────────────────────────────────────────────────────

/// DRGB with a 16-bit big-endian start index, so a strip longer than one datagram can be sent in
/// pieces. Big-endian on the wire whatever either end's native order is — getting this backwards
/// would put a frame's second half at pixel 0x6400 instead of pixel 100.
static void dnrgb_start_index_is_big_endian(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    const uint8_t wire[] = { ORBIT_RT_DNRGB, 2, 0x00, 0x0A, 1, 2, 3, 4, 5, 6 };  // start = 10
    CHECK(orbit_realtime_decode(wire, sizeof(wire), frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.pixels == 2 && info.first == 10 && info.last == 11,
          "two pixels at 10 and 11, got %u at %u..%u", (unsigned)info.pixels, (unsigned)info.first,
          (unsigned)info.last);
    CHECK(pixel_is(10, 1, 2, 3) && pixel_is(11, 4, 5, 6), "written where the index says");
    CHECK(pixel_is(9, 0, 0, 0) && pixel_is(12, 0, 0, 0), "and nowhere else");
    CHECK(!info.from_zero, "a non-zero start is not a whole frame");

    // The same packet with the bytes swapped would be start = 2560, entirely off a 99-LED strip.
    reset_frame(0);
    const uint8_t swapped[] = { ORBIT_RT_DNRGB, 2, 0x0A, 0x00, 1, 2, 3 };
    CHECK(orbit_realtime_decode(swapped, sizeof(swapped), frame, LEDS, &info) == ORBIT_RT_DECODE_OK,
          "an out-of-range start is not malformed");
    CHECK(info.pixels == 0, "and paints nothing, got %u", (unsigned)info.pixels);
    CHECK(info.out_of_range == 1, "one pixel had nowhere to go");
}

/// A start index of 0 makes DNRGB equivalent to DRGB.
static void dnrgb_from_zero_is_a_whole_frame(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    const uint8_t wire[] = { ORBIT_RT_DNRGB, 2, 0x00, 0x00, 9, 8, 7 };
    CHECK(orbit_realtime_decode(wire, sizeof(wire), frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.from_zero, "start 0 rewrites from pixel 0");
    CHECK(pixel_is(0, 9, 8, 7), "at pixel 0");
}

/// Two bytes of header and nothing else is not a DNRGB packet.
static void dnrgb_without_a_start_index_is_malformed(void)
{
    orbit_rt_frame_t info;
    reset_frame(0x77);
    const uint8_t one_byte[] = { ORBIT_RT_DNRGB, 2, 0x00 };
    CHECK(orbit_realtime_decode(one_byte, sizeof(one_byte), frame, LEDS, &info)
              == ORBIT_RT_DECODE_TOO_SHORT,
          "a one-byte start index is truncated");
    const uint8_t none[] = { ORBIT_RT_DNRGB, 2 };
    CHECK(orbit_realtime_decode(none, sizeof(none), frame, LEDS, &info) == ORBIT_RT_DECODE_TOO_SHORT,
          "no start index at all is truncated");
    CHECK(pixel_is(0, 0x77, 0x77, 0x77), "and nothing is painted");
}

/// A run that starts on the strip and walks off the end, and the largest datagram DNRGB can fill.
static void dnrgb_runs_off_the_end_and_stops(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    pkt[0] = ORBIT_RT_DNRGB;
    pkt[1] = 2;
    pkt[2] = 0;
    pkt[3] = (uint8_t)(LEDS - 2);  // start at 97: pixels 97, 98, then off the end
    for (int i = 0; i < 5 * 3; i++) pkt[4 + i] = 0xAB;
    CHECK(orbit_realtime_decode(pkt, 4 + 5 * 3, frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.pixels == 2, "only 97 and 98 exist, got %u", (unsigned)info.pixels);
    CHECK(info.out_of_range == 3, "three pixels ran off the end, got %u",
          (unsigned)info.out_of_range);
    CHECK(pixel_is(LEDS - 1, 0xAB, 0xAB, 0xAB), "the last pixel is painted");
    CHECK(canaries_intact(), "and the run stopped there");

    // The largest valid DNRGB datagram: 1472 - 2 header - 2 index = 1468 bytes, 489 pixels.
    reset_frame(0);
    pkt[2] = 0;
    pkt[3] = 0;
    memset(&pkt[4], 0x3C, ORBIT_RT_BUFFER_SIZE - 4);
    CHECK(orbit_realtime_decode(pkt, ORBIT_RT_BUFFER_SIZE, frame, LEDS, &info) == ORBIT_RT_DECODE_OK,
          "the largest DNRGB datagram decodes");
    CHECK(info.pixels == LEDS, "clamped to the strip, got %u", (unsigned)info.pixels);
    CHECK(info.out_of_range == (ORBIT_RT_BUFFER_SIZE - 4) / 3 - LEDS,
          "489 - 99 = %d off the end, got %u", (ORBIT_RT_BUFFER_SIZE - 4) / 3 - LEDS,
          (unsigned)info.out_of_range);
    CHECK(canaries_intact(), "no overrun");

    // A start index at the very top of the 16-bit range must not wrap round to pixel 0.
    reset_frame(0x5F);
    pkt[2] = 0xFF;
    pkt[3] = 0xFF;
    CHECK(orbit_realtime_decode(pkt, 4 + 3 * 4, frame, LEDS, &info) == ORBIT_RT_DECODE_OK, "ok");
    CHECK(info.pixels == 0, "start 65535 is off any strip, got %u", (unsigned)info.pixels);
    CHECK(pixel_is(0, 0x5F, 0x5F, 0x5F), "**and must not have wrapped onto pixel 0**");
}

/// A stream of partial updates has to accumulate. This is the property that forces the listener to
/// keep one frame buffer rather than decoding into a scratch area per packet.
static void partial_updates_accumulate(void)
{
    orbit_rt_frame_t info;
    reset_frame(0);
    const uint8_t a[] = { ORBIT_RT_DNRGB, 2, 0, 0, 1, 1, 1 };
    const uint8_t b[] = { ORBIT_RT_WARLS, 2, 50, 2, 2, 2 };
    const uint8_t c[] = { ORBIT_RT_DNRGB, 2, 0, 98, 3, 3, 3 };
    orbit_realtime_decode(a, sizeof(a), frame, LEDS, &info);
    orbit_realtime_decode(b, sizeof(b), frame, LEDS, &info);
    orbit_realtime_decode(c, sizeof(c), frame, LEDS, &info);
    CHECK(pixel_is(0, 1, 1, 1), "the first packet's pixel survived the next two");
    CHECK(pixel_is(50, 2, 2, 2), "so did the second's");
    CHECK(pixel_is(98, 3, 3, 3), "and the third landed on the last pixel");
    CHECK(pixel_is(1, 0, 0, 0), "everything else is still black");
}

// ── The encoder ───────────────────────────────────────────────────────────────────────────────────
//
// The quadrature states below are `(a << 1) | b` in the *logical* orientation — the module inverts for
// the active-low wiring before it ever reaches the decoder. Clockwise is 00 → 10 → 11 → 01 → 00, four
// steps, which is one detent of an EC11.

static const uint8_t CW[4] = { 2, 3, 1, 0 };   // the states following 00, going forward
static const uint8_t CCW[4] = { 1, 3, 2, 0 };  // and going back

static void feed(orbit_encoder_t *e, const uint8_t *states, int n)
{
    for (int i = 0; i < n; i++) orbit_encoder_edge(e, (states[i] >> 1) & 1u, states[i] & 1u);
}

/// Four quadrature steps make one detent, in both directions.
static void four_steps_make_one_detent(void)
{
    orbit_encoder_t e;
    orbit_encoder_init(&e, 0, 0);
    feed(&e, CW, 4);
    CHECK(e.raw == 4, "a full cycle forward is four steps, got %d", (int)e.raw);
    CHECK(orbit_encoder_take_detents(&e) == 1, "which is one detent");
    CHECK(e.raw == 0, "with nothing left over");

    orbit_encoder_init(&e, 0, 0);
    feed(&e, CCW, 4);
    CHECK(e.raw == -4, "a full cycle back is minus four steps, got %d", (int)e.raw);
    CHECK(orbit_encoder_take_detents(&e) == -1, "which is minus one detent");

    orbit_encoder_init(&e, 0, 0);
    for (int i = 0; i < 3; i++) feed(&e, CW, 4);
    CHECK(orbit_encoder_take_detents(&e) == 3, "three clicks of a spin");
}

/// A partial turn is *kept*, not rounded away, so a slow hand eventually moves the brightness rather
/// than losing an edge per poll for ever.
static void a_partial_turn_is_carried_over(void)
{
    orbit_encoder_t e;
    orbit_encoder_init(&e, 0, 0);
    feed(&e, CW, 3);
    CHECK(orbit_encoder_take_detents(&e) == 0, "three steps is not yet a click");
    CHECK(e.raw == 3, "and all three are still owed, got %d", (int)e.raw);
    feed(&e, &CW[3], 1);
    CHECK(orbit_encoder_take_detents(&e) == 1, "the fourth step completes it");
    CHECK(e.raw == 0, "leaving nothing");

    // The same in reverse: truncation toward zero must not let one backwards step count as a click.
    orbit_encoder_init(&e, 0, 0);
    feed(&e, CCW, 3);
    CHECK(orbit_encoder_take_detents(&e) == 0, "three steps back is not yet a click either");
    CHECK(e.raw == -3, "and the debt is negative, got %d", (int)e.raw);

    // Five steps forward is one click with one owed.
    orbit_encoder_init(&e, 0, 0);
    feed(&e, CW, 4);
    feed(&e, CW, 1);
    CHECK(orbit_encoder_take_detents(&e) == 1, "five steps is one click");
    CHECK(e.raw == 1, "with one step owed, got %d", (int)e.raw);
}

/// **Contact bounce.** A chattering contact retraces its own edge, and the decoder must net it out to
/// zero rather than invent counts. This is the case the whole transition-table approach exists for.
static void bounce_nets_out_to_zero(void)
{
    orbit_encoder_t e;
    orbit_encoder_init(&e, 0, 0);
    // A bounces four times on the way out of 00 before settling in state 10.
    const uint8_t chatter[] = { 2, 0, 2, 0, 2, 0, 2 };
    feed(&e, chatter, (int)sizeof(chatter));
    CHECK(e.raw == 1, "a bounced single edge is worth exactly one step, got %d", (int)e.raw);
    CHECK(orbit_encoder_take_detents(&e) == 0, "and nowhere near a detent");

    // A whole detent whose every edge bounces once must still be exactly one detent.
    orbit_encoder_init(&e, 0, 0);
    uint8_t prev = 0;
    for (int i = 0; i < 4; i++) {
        const uint8_t s = CW[i];
        orbit_encoder_edge(&e, (s >> 1) & 1u, s & 1u);
        orbit_encoder_edge(&e, (prev >> 1) & 1u, prev & 1u);  // bounce back
        orbit_encoder_edge(&e, (s >> 1) & 1u, s & 1u);        // and settle
        prev = s;
    }
    CHECK(orbit_encoder_take_detents(&e) == 1, "a bouncy click is still one click");
}

/// Both bits changing at once is an impossible transition: an edge was missed. Returning 0 costs a
/// count; returning a guess would move the knob the wrong way, which is the failure a user notices.
static void an_illegal_transition_counts_nothing(void)
{
    orbit_encoder_t e;
    orbit_encoder_init(&e, 0, 0);
    orbit_encoder_edge(&e, 1, 1);  // 00 -> 11
    CHECK(e.raw == 0, "00 -> 11 is impossible and must count 0, got %d", (int)e.raw);
    orbit_encoder_edge(&e, 0, 0);  // 11 -> 00
    CHECK(e.raw == 0, "and so is 11 -> 00, got %d", (int)e.raw);
    orbit_encoder_edge(&e, 0, 1);  // 00 -> 01, a real edge, backwards
    CHECK(e.raw == -1, "a real edge after an illegal one still counts, got %d", (int)e.raw);

    // Standing still counts nothing at all — a spurious interrupt with no level change.
    orbit_encoder_init(&e, 1, 0);
    for (int i = 0; i < 10; i++) orbit_encoder_edge(&e, 1, 0);
    CHECK(e.raw == 0, "no change is no count, got %d", (int)e.raw);
}

/// Turning back the way you came must undo, not accumulate.
static void a_reversal_undoes_itself(void)
{
    orbit_encoder_t e;
    orbit_encoder_init(&e, 0, 0);
    feed(&e, CW, 4);
    // Retrace: from 00, the reverse of the forward path.
    const uint8_t back[] = { 1, 3, 2, 0 };
    feed(&e, back, 4);
    CHECK(e.raw == 0, "forward then back is nowhere, got %d", (int)e.raw);
    CHECK(orbit_encoder_take_detents(&e) == 0, "and no detent either way");

    // Two forward, reverse mid-detent, two back: still nowhere, and still no click.
    orbit_encoder_init(&e, 0, 0);
    feed(&e, CW, 2);
    const uint8_t undo[] = { 2, 0 };
    feed(&e, undo, 2);
    CHECK(e.raw == 0, "a reversal mid-detent nets out, got %d", (int)e.raw);
}

/// Seeding `prev` from the resting pins is what stops the first touch after a reboot from jumping.
static void init_seeds_the_previous_state(void)
{
    orbit_encoder_t e;
    orbit_encoder_init(&e, 1, 1);  // the knob is resting between detents at 11
    CHECK(e.prev == 3, "prev is (a<<1)|b, got %u", (unsigned)e.prev);
    CHECK(e.raw == 0, "and nothing is owed yet");
    orbit_encoder_edge(&e, 0, 1);  // 11 -> 01, one step forward
    CHECK(e.raw == 1, "the first real edge counts once, got %d", (int)e.raw);
}

// ── The button ────────────────────────────────────────────────────────────────────────────────────
//
// `orbit_button_poll` is called every 10 ms on the device; the tests call it at whatever instants make
// the boundary visible.

static void short_press_fires_on_release(void)
{
    orbit_button_t b;
    orbit_button_init(&b, 1000);
    CHECK(orbit_button_poll(&b, true, 1000) == ORBIT_BUTTON_NONE, "the press itself fires nothing");
    CHECK(orbit_button_down(&b), "but the button is now down");
    CHECK(orbit_button_poll(&b, true, 1100) == ORBIT_BUTTON_NONE, "still held, still nothing");
    CHECK(orbit_button_poll(&b, false, 1200) == ORBIT_BUTTON_SHORT_PRESS,
          "the release is the gesture");
    CHECK(!orbit_button_down(&b), "and the button is up again");
    CHECK(orbit_button_poll(&b, false, 1300) == ORBIT_BUTTON_NONE, "it fires once, not repeatedly");
}

/// **The boundary.** 700 ms exactly is a long press; a millisecond under it is not.
static void long_press_boundary(void)
{
    orbit_button_t b;
    orbit_button_init(&b, 0);
    orbit_button_poll(&b, true, 1000);
    CHECK(orbit_button_poll(&b, true, 1000 + ORBIT_BUTTON_LONG_PRESS_MS - 1) == ORBIT_BUTTON_NONE,
          "one millisecond short of %u is not a long press",
          (unsigned)ORBIT_BUTTON_LONG_PRESS_MS);
    CHECK(orbit_button_poll(&b, true, 1000 + ORBIT_BUTTON_LONG_PRESS_MS) == ORBIT_BUTTON_LONG_PRESS,
          "exactly %u is", (unsigned)ORBIT_BUTTON_LONG_PRESS_MS);
    CHECK(orbit_button_poll(&b, true, 1000 + ORBIT_BUTTON_LONG_PRESS_MS + 500) == ORBIT_BUTTON_NONE,
          "and it fires once, not every poll while held");

    // Releasing after a long press must NOT also toggle the power — the bug this guards is a colour
    // change followed by the strip switching off.
    CHECK(orbit_button_poll(&b, false, 3000) == ORBIT_BUTTON_NONE,
          "**a long press must not also short-press on release**");

    // A press just under the boundary and released is a short press, not both and not neither.
    orbit_button_init(&b, 0);
    orbit_button_poll(&b, true, 5000);
    CHECK(orbit_button_poll(&b, false, 5000 + ORBIT_BUTTON_LONG_PRESS_MS - 1)
              == ORBIT_BUTTON_SHORT_PRESS,
          "released a millisecond early, so it is a short press");
}

/// Turning the knob while holding is the effect gesture, and the release afterwards must do nothing.
static void a_consumed_hold_does_not_toggle(void)
{
    orbit_button_t b;
    orbit_button_init(&b, 0);
    orbit_button_poll(&b, true, 1000);
    orbit_button_consume(&b);  // the knob moved
    CHECK(orbit_button_poll(&b, true, 1000 + ORBIT_BUTTON_LONG_PRESS_MS + 10) == ORBIT_BUTTON_NONE,
          "a consumed hold must not become a colour change either");
    CHECK(orbit_button_poll(&b, false, 3000) == ORBIT_BUTTON_NONE,
          "and releasing it must not switch the strip off");

    // The next press starts clean.
    CHECK(orbit_button_poll(&b, true, 4000) == ORBIT_BUTTON_NONE, "press again");
    CHECK(orbit_button_poll(&b, false, 4100) == ORBIT_BUTTON_SHORT_PRESS,
          "the following press is an ordinary short press");
}

/// **Contact bounce on the button.** A level that flickers inside the debounce window is not believed.
static void debounce_swallows_a_bounce_train(void)
{
    orbit_button_t b;
    orbit_button_init(&b, 0);
    orbit_button_poll(&b, true, 1000);  // the real press
    CHECK(orbit_button_down(&b), "accepted");

    // The contact chatters open and shut every 3 ms for 20 ms. None of it may be believed, and in
    // particular none of it may produce a short press.
    orbit_button_event_t seen = ORBIT_BUTTON_NONE;
    for (uint32_t t = 1003; t < 1023; t += 3) {
        const orbit_button_event_t ev = orbit_button_poll(&b, (t / 3) % 2 == 0, t);
        if (ev != ORBIT_BUTTON_NONE) seen = ev;
    }
    CHECK(seen == ORBIT_BUTTON_NONE, "a bounce train inside the debounce window fires nothing");
    CHECK(orbit_button_down(&b), "and the button is still considered down");

    // Past the window, a genuine release is believed.
    CHECK(orbit_button_poll(&b, false, 1030) == ORBIT_BUTTON_SHORT_PRESS,
          "a release after the window is a real one");

    // And a bounce on release cannot re-press it inside the window.
    CHECK(orbit_button_poll(&b, true, 1040) == ORBIT_BUTTON_NONE, "a bounce back to pressed at +10ms");
    CHECK(!orbit_button_down(&b), "is not believed");
    CHECK(orbit_button_poll(&b, true, 1060) == ORBIT_BUTTON_NONE, "but at +30ms it is a real press");
    CHECK(orbit_button_down(&b), "and takes effect");
}

// ── What the gestures change ──────────────────────────────────────────────────────────────────────

static void brightness_clamps_at_both_ends(void)
{
    CHECK(orbit_ui_brightness_after(128, 1) == 128 + ORBIT_ENCODER_BRIGHTNESS_STEP,
          "one click up is one step");
    CHECK(orbit_ui_brightness_after(128, -1) == 128 - ORBIT_ENCODER_BRIGHTNESS_STEP,
          "one click down is one step");
    CHECK(orbit_ui_brightness_after(250, 5) == 255, "it clamps at 255");
    // Floors at 1, not 0: zero is indistinguishable from off, and a knob that switches the strip off
    // at one end but cannot switch it back on is a trap.
    CHECK(orbit_ui_brightness_after(4, -1) == 1, "**and floors at 1, not 0**");
    CHECK(orbit_ui_brightness_after(1, -100) == 1, "however hard it is turned");
    CHECK(orbit_ui_brightness_after(255, 1000000) == 255, "a fast spin cannot overflow upward");
    CHECK(orbit_ui_brightness_after(0, -1000000) == 1, "nor wrap downward");
    // The wrap this exists to prevent: 4 - 8 in eight bits is 252, a full-brightness flash in a dark
    // room from a click *downwards*.
    CHECK(orbit_ui_brightness_after(4, -1) != 252, "a downward click must never brighten");
}

static void the_effect_list_wraps_both_ways(void)
{
    const uint8_t n = ORBIT_UI_EFFECT_COUNT;
    CHECK(orbit_ui_effect_index_after(0, 1, n) == 1, "forward one");
    CHECK(orbit_ui_effect_index_after(n - 1, 1, n) == 0, "off the end wraps to the start");
    CHECK(orbit_ui_effect_index_after(0, -1, n) == n - 1, "back past the start wraps to the end");
    CHECK(orbit_ui_effect_index_after(0, -(int32_t)n, n) == 0, "a whole lap back is a no-op");
    CHECK(orbit_ui_effect_index_after(2, 100000, n) == (uint8_t)((2 + 100000) % n),
          "a fast spin forward still lands somewhere sensible");
    CHECK(orbit_ui_effect_index_after(2, -100000, n) < n, "and so does one backwards");
    CHECK(orbit_ui_effect_index_after(0, 1, 0) == 0, "an empty list must not divide by zero");

    // The ids themselves: WLED's numbers, so the knob and the phone name the same effect.
    CHECK(orbit_ui_effect_id(0) == 0, "index 0 is Solid");
    CHECK(orbit_ui_effect_id(1) == 2, "index 1 is Breathe (WLED fx 2)");
    CHECK(orbit_ui_effect_id(ORBIT_UI_EFFECT_COUNT - 1) == 70, "the last is Noise (WLED fx 70)");
    CHECK(orbit_ui_effect_id(200) == 0, "an out-of-range index falls back to Solid, not off the end");
}

static void the_swatches_are_the_apps(void)
{
    const orbit_rgb_t warm = orbit_ui_swatch(0);
    // The default colour in `orbit_state.c` is (255,160,0) and the app's first swatch is 0xFFA000.
    // They have to be the same colour or a fresh node disagrees with the phone about its own state.
    CHECK(warm.r == 255 && warm.g == 160 && warm.b == 0, "swatch 0 is Warm (255,160,0), got (%u,%u,%u)",
          warm.r, warm.g, warm.b);
    const orbit_rgb_t white = orbit_ui_swatch(1);
    CHECK(white.r == 255 && white.g == 255 && white.b == 255, "swatch 1 is white");
    const orbit_rgb_t pink = orbit_ui_swatch(ORBIT_UI_SWATCH_COUNT - 1);
    CHECK(pink.r == 0xFF && pink.g == 0x00 && pink.b == 0x82, "the last swatch is Pink (0xFF0082)");
    const orbit_rgb_t oob = orbit_ui_swatch(200);
    CHECK(oob.r == 255 && oob.g == 160 && oob.b == 0, "an out-of-range index falls back to Warm");

    uint8_t i = 0;
    for (int n = 0; n < ORBIT_UI_SWATCH_COUNT; n++) i = orbit_ui_swatch_index_after(i);
    CHECK(i == 0, "twelve long presses return to the first swatch, got %u", (unsigned)i);
    CHECK(orbit_ui_swatch_index_after(ORBIT_UI_SWATCH_COUNT - 1) == 0, "and the last wraps to 0");
}

// ── ────────────────────────────────────────────────────────────────────────────────────────────────

int main(void)
{
    hold_byte_becomes_a_deadline();
    a_packet_too_short_to_mean_anything();
    a_header_with_no_pixels();
    a_null_frame_still_parses_the_header();
    an_unknown_protocol_is_reported_not_ignored();

    the_daemons_packet_decodes();
    a_full_strip_frame_is_299_bytes();
    a_truncated_frame_drops_the_partial_pixel();
    a_frame_longer_than_the_strip_is_clamped();
    the_largest_valid_drgb_packet();

    drgbw_folds_white_in_and_saturates();
    drgbw_truncated_and_clamped();

    warls_touches_only_the_pixels_it_names();
    warls_truncated_entry_is_dropped();

    dnrgb_start_index_is_big_endian();
    dnrgb_from_zero_is_a_whole_frame();
    dnrgb_without_a_start_index_is_malformed();
    dnrgb_runs_off_the_end_and_stops();
    partial_updates_accumulate();

    four_steps_make_one_detent();
    a_partial_turn_is_carried_over();
    bounce_nets_out_to_zero();
    an_illegal_transition_counts_nothing();
    a_reversal_undoes_itself();
    init_seeds_the_previous_state();

    short_press_fires_on_release();
    long_press_boundary();
    a_consumed_hold_does_not_toggle();
    debounce_swallows_a_bounce_train();

    brightness_clamps_at_both_ends();
    the_effect_list_wraps_both_ways();
    the_swatches_are_the_apps();

    if (failures == 0) {
        printf("  all %d orbit_protocol checks passed\n", checks);
        return 0;
    }
    printf("  %d of %d check(s) failed\n", failures, checks);
    return 1;
}
