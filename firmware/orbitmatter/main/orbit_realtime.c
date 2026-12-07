#include "orbit_realtime.h"

#include <string.h>

// Everything above this line is portable C. Everything below `#ifdef ESP_PLATFORM`, further down, is
// not — and that boundary is load-bearing rather than tidy. `test/test_orbit_protocol.c` compiles
// *this file* with the host compiler; `ESP_PLATFORM` is defined only by the IDF build (it is in
// `build/compile_commands.json` as `-DESP_PLATFORM`), so on the laptop the sockets and the FreeRTOS
// task simply are not there and the decoder is reachable on its own.
//
// The alternative — a fifth `orbit_realtime_decode.c` — would have been `#ifdef`-free, and was not
// chosen because it puts the protocol comments in one file and the protocol code in another, which is
// exactly the split that lets the two drift.

// ── The pure decoder ──────────────────────────────────────────────────────────────────────────────

uint32_t orbit_realtime_hold_ms(uint8_t timeout_secs)
{
    if (timeout_secs == 255) return ORBIT_HOLD_INDEFINITE;
    return (uint32_t)timeout_secs * 1000UL + ORBIT_REALTIME_GRACE_MS;
}

/// FastLED's `qadd8`. Saturating, because the alternative wraps: 200 + 100 would come out as 44, and a
/// bright white pixel would render as a dark one — the single most visible arithmetic bug available
/// here. Only DRGBW needs it.
static inline uint8_t qadd8(uint8_t a, uint8_t b)
{
    unsigned t = (unsigned)a + (unsigned)b;
    return t > 255u ? 255u : (uint8_t)t;
}

/// Record one written pixel in `info`. Kept in one place so `first`/`last` cannot disagree with
/// `pixels` in one protocol's branch and not another's.
static inline void note_written(orbit_rt_frame_t *info, uint16_t index)
{
    if (info->pixels == 0) {
        info->first = index;
        info->last = index;
    } else {
        if (index < info->first) info->first = index;
        if (index > info->last) info->last = index;
    }
    info->pixels++;
}

orbit_rt_decode_t orbit_realtime_decode(const uint8_t *pkt, size_t len,
                                        orbit_rgb_t *frame, uint16_t frame_len,
                                        orbit_rt_frame_t *info)
{
    orbit_rt_frame_t local;
    if (info == NULL) info = &local;
    memset(info, 0, sizeof(*info));

    // Two bytes of header are the minimum that carries any meaning at all. A zero-length datagram is
    // legal UDP and does arrive — a port scan produces them — so this is a real branch, not a
    // formality.
    if (pkt == NULL || len < 2) return ORBIT_RT_DECODE_TOO_SHORT;

    info->proto = pkt[0];
    info->hold_ms = orbit_realtime_hold_ms(pkt[1]);

    const uint8_t *body = pkt + 2;
    const size_t body_len = len - 2;

    // A caller with nowhere to put pixels still gets the header parsed, because the header is what
    // the hold window and the "something is streaming" flag are made of. It just writes nothing.
    if (frame == NULL) frame_len = 0;

    switch (info->proto) {
    case ORBIT_RT_DRGB: {
        // Three bytes per LED from pixel 0. A trailing partial pixel is discarded rather than
        // guessed at: integer division floors, and a packet that is one or two bytes short of a
        // whole pixel is a truncated datagram, not a colour.
        const size_t claimed = body_len / 3;
        const uint16_t n = claimed > frame_len ? frame_len : (uint16_t)claimed;
        for (uint16_t i = 0; i < n; i++) {
            frame[i].r = body[i * 3 + 0];
            frame[i].g = body[i * 3 + 1];
            frame[i].b = body[i * 3 + 2];
            note_written(info, i);
        }
        info->out_of_range = (uint16_t)(claimed - n);
        info->from_zero = true;
        // A short frame leaves the tail of `frame` as it was rather than blacking it. wled.rs pads
        // its own frames to the strip length ("A short pixel list must not leave the tail of the
        // strip showing stale colour"), so a short frame from Orbit cannot happen; from anything else
        // it means the sender thinks the strip is shorter, and holding the tail is less alarming than
        // a hard dark edge.
        break;
    }

    case ORBIT_RT_DRGBW: {
        const size_t claimed = body_len / 4;
        const uint16_t n = claimed > frame_len ? frame_len : (uint16_t)claimed;
        for (uint16_t i = 0; i < n; i++) {
            // The white channel is folded in additively. This strip is WS2812B — plain RGB, no white
            // LED — so discarding W would make an RGBW sender's whites come out dim and tinted, and
            // there is no fourth channel to send it to.
            const uint8_t w = body[i * 4 + 3];
            frame[i].r = qadd8(body[i * 4 + 0], w);
            frame[i].g = qadd8(body[i * 4 + 1], w);
            frame[i].b = qadd8(body[i * 4 + 2], w);
            note_written(info, i);
        }
        info->out_of_range = (uint16_t)(claimed - n);
        info->from_zero = true;
        break;
    }

    case ORBIT_RT_WARLS: {
        // Sparse: index, r, g, b per pixel. Only the named pixels change, which is the whole reason
        // the protocol exists — and the reason `frame` has to persist between calls.
        const size_t count = body_len / 4;
        for (size_t i = 0; i < count; i++) {
            const uint8_t idx = body[i * 4 + 0];
            if (idx >= frame_len) {
                // A sender with a longer strip in mind. Skipped, not clamped: clamping would pile
                // every out-of-range pixel onto the last LED and make it flicker.
                info->out_of_range++;
                continue;
            }
            frame[idx].r = body[i * 4 + 1];
            frame[idx].g = body[i * 4 + 2];
            frame[idx].b = body[i * 4 + 3];
            note_written(info, idx);
        }
        // WARLS's index is one byte, so it cannot address pixel 256 or beyond whatever the strip
        // length is. That is the protocol's limit, not ours, and there is nothing to do about it.
        info->from_zero = false;
        break;
    }

    case ORBIT_RT_DNRGB: {
        // Like DRGB but with a 16-bit big-endian start index, so a strip longer than one datagram can
        // be sent in pieces. Big-endian on the wire regardless of either end's native order.
        if (body_len < 2) return ORBIT_RT_DECODE_TOO_SHORT;
        const uint16_t start = (uint16_t)(((uint16_t)body[0] << 8) | body[1]);
        const uint8_t *px = body + 2;
        const size_t claimed = (body_len - 2) / 3;
        for (size_t i = 0; i < claimed; i++) {
            // 32-bit, so `start + i` cannot wrap round to pixel 0 and paint the wrong end of the
            // strip. The loop would break before reaching 65536 anyway on any real strip length, but
            // the arithmetic should not need that argument to be safe.
            const uint32_t target = (uint32_t)start + (uint32_t)i;
            if (target >= frame_len) {
                info->out_of_range = (uint16_t)(claimed - i);
                break;
            }
            frame[target].r = px[i * 3 + 0];
            frame[target].g = px[i * 3 + 1];
            frame[target].b = px[i * 3 + 2];
            note_written(info, (uint16_t)target);
        }
        info->from_zero = (start == 0);
        break;
    }

    default:
        // Counted rather than silently ignored, and the header fields are still filled in so the
        // caller can see *something* arriving. An unrecognised first byte usually means a sender
        // configured for DDP (port 4048) or E1.31 (5568) is pointed at this port, and that is
        // invisible from the sending end — it looks exactly like a dead strip.
        return ORBIT_RT_DECODE_UNKNOWN_PROTO;
    }

    return ORBIT_RT_DECODE_OK;
}

// ── The listener ──────────────────────────────────────────────────────────────────────────────────

#ifdef ESP_PLATFORM

#include <errno.h>

#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "lwip/sockets.h"

#include "orbit_led.h"

static const char *TAG = "orbit_rt";

/// One datagram, plus one byte. The extra byte is how an oversized packet is *detected*: `recvfrom`
/// on a datagram socket discards whatever does not fit and reports only what it copied, so a 1473-byte
/// buffer that comes back full means the sender sent at least that much and the frame is truncated
/// garbage. With a 1472-byte buffer the same packet would decode as a plausible short frame.
static uint8_t s_rx[ORBIT_RT_BUFFER_SIZE + 1];

/// The frame the stream is building up. Persistent across packets because WARLS and DNRGB are partial
/// updates; see the module note. 99 * 3 = 297 bytes.
static orbit_rgb_t s_frame[ORBIT_LED_COUNT];

static int s_sock = -1;
static TaskHandle_t s_task;

/// The same clock `orbit_http.c` uses for `orbit_realtime_holds`.
///
/// Not the same one `orbit_led.c` uses — that reads `xTaskGetTickCount() * portTICK_PERIOD_MS`, which
/// at the default 100 Hz tick agrees with this to within 10 ms. Both are monotonic from boot, the
/// shortest hold window is 2400 ms, so the disagreement cannot decide anything. Noted rather than
/// unified because unifying it means editing `orbit_led.c`, which is not this change's to edit.
static inline uint32_t now_ms(void)
{
    return (uint32_t)(esp_timer_get_time() / 1000);
}

// ── Book-keeping ──────────────────────────────────────────────────────────────────────────────────
//
// This task is the only writer of `orbit_realtime_t`, so read-modify-write through
// `orbit_realtime_get` / `orbit_realtime_set` cannot lose an update to a racing writer. Readers still
// get a consistent snapshot, which is the property `orbit_state.c` exists to provide.

/// Record that a packet arrived, whatever it turned out to contain.
///
/// Done **before** the `lor` check, on purpose, and the Arduino build says why: "ignore realtime until
/// the stream stops" (`lor == 1`) can only ever expire if the firmware keeps noticing that the stream
/// has not stopped.
static void note_packet(uint32_t hold_ms, uint32_t source_ip)
{
    orbit_realtime_t rt = orbit_realtime_get();
    rt.last_packet_ms = now_ms();
    rt.hold_ms = hold_ms;
    rt.source_ip = source_ip;
    rt.active = true;
    // "UDP" exactly, not a prettier string. `daemon/src/integration/light.rs` records what it observed
    // from the real device — "WLED reports live=true, lm=UDP, lip=<this laptop>" — and wled.rs prints
    // this field back to the user in its self-test. Changing the spelling would make a passing test
    // read like a failing one.
    rt.proto_name = "UDP";
    orbit_realtime_set(&rt);
}

static void count_frame(void)
{
    orbit_realtime_t rt = orbit_realtime_get();
    rt.frames++;
    orbit_realtime_set(&rt);
}

static void count_dropped(void)
{
    orbit_realtime_t rt = orbit_realtime_get();
    rt.frames_dropped++;
    orbit_realtime_set(&rt);
}

static void count_overridden(void)
{
    orbit_realtime_t rt = orbit_realtime_get();
    rt.frames_overridden++;
    orbit_realtime_set(&rt);
}

/// The one edit this module makes to the node's intent. See `orbit_realtime_expire`.
static void clear_lor_one(orbit_node_state_t *state, void *ctx)
{
    (void)ctx;
    if (state->lor == 1) state->lor = 0;
}

/// `lor == 1` means "ignore realtime until the stream stops, then fall back to 0". Something has to be
/// the "then", and this is it — the same job `expireRealtime()` did in `orbitnode/.../state.h`:
///
///     realtime.active = false;
///     realtime.protoName = "";
///     if (state.lor == 1) state.lor = 0;
///
/// **This is an automatic action writing to the store that records what the user asked for**, which
/// CLAUDE.md warns about, so it is worth being explicit about why it is allowed here. The rule exists
/// because an automatic write can silently undo an instruction. This one does not: `lor == 1` *is* the
/// instruction "until the stream stops", and clearing it when the stream stops is carrying it out, not
/// overruling it. `lor == 2` — "ignore realtime until reboot" — is deliberately left alone, because
/// there the user asked for something this function has no business ending.
void orbit_realtime_expire(uint32_t at_ms)
{
    orbit_realtime_t rt = orbit_realtime_get();
    if (!rt.active) return;
    if (rt.hold_ms == ORBIT_HOLD_INDEFINITE) return;
    // Unsigned subtraction, so this stays correct across the 49-day wrap of a millisecond counter
    // rather than going true for the whole second half of the range.
    if ((at_ms - rt.last_packet_ms) < rt.hold_ms) return;

    rt.active = false;
    rt.proto_name = "";
    orbit_realtime_set(&rt);

    orbit_state_modify(clear_lor_one, NULL);
    ESP_LOGI(TAG, "stream from %u.%u.%u.%u stopped after %u frames",
             (unsigned)(rt.source_ip & 0xFF), (unsigned)((rt.source_ip >> 8) & 0xFF),
             (unsigned)((rt.source_ip >> 16) & 0xFF), (unsigned)((rt.source_ip >> 24) & 0xFF),
             (unsigned)rt.frames);
}

// ── One packet ────────────────────────────────────────────────────────────────────────────────────

static void handle_packet(const uint8_t *pkt, size_t len, uint32_t source_ip)
{
    orbit_rt_frame_t info;
    // Decoded into `s_frame` before the `lor` check rather than after. `lor` suppresses *painting*,
    // not receiving: a WARLS stream that was suppressed for ten seconds and then allowed through
    // would otherwise resume with a frame full of pixels nobody had ever sent.
    const orbit_rt_decode_t status = orbit_realtime_decode(pkt, len, s_frame, ORBIT_LED_COUNT, &info);

    if (status == ORBIT_RT_DECODE_TOO_SHORT) {
        count_dropped();
        return;
    }

    note_packet(info.hold_ms, source_ip);

    if (status == ORBIT_RT_DECODE_UNKNOWN_PROTO) {
        count_dropped();
        // Logged at warning and only here: this is the case where the sender believes it is working.
        ESP_LOGW(TAG, "unknown realtime protocol %u from %u.%u.%u.%u (DDP is port 4048, E1.31 5568)",
                 (unsigned)info.proto, (unsigned)(source_ip & 0xFF),
                 (unsigned)((source_ip >> 8) & 0xFF), (unsigned)((source_ip >> 16) & 0xFF),
                 (unsigned)((source_ip >> 24) & 0xFF));
        return;
    }

    if (orbit_state_get().lor != 0) {
        count_overridden();
        return;  // understood, deliberately not painted
    }

    // Always the whole strip, never `info.pixels`. `orbit_led_submit_frame` blacks everything past
    // `count`, so submitting a short DRGB frame's length would turn the tail off — the opposite of
    // the "hold the tail" behaviour the decoder deliberately implements, and it would black the whole
    // strip on every sparse WARLS packet.
    orbit_led_submit_frame(s_frame, ORBIT_LED_COUNT);
    count_frame();
}

// ── The socket ────────────────────────────────────────────────────────────────────────────────────

static int open_socket(void)
{
    const int sock = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    if (sock < 0) {
        ESP_LOGE(TAG, "socket() failed: errno %d", errno);
        return -1;
    }

    struct sockaddr_in addr = { 0 };
    addr.sin_family = AF_INET;
    addr.sin_port = htons(ORBIT_REALTIME_PORT);
    addr.sin_addr.s_addr = htonl(INADDR_ANY);
    if (bind(sock, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        ESP_LOGE(TAG, "bind(%d) failed: errno %d", ORBIT_REALTIME_PORT, errno);
        close(sock);
        return -1;
    }

    // A receive timeout, not a non-blocking socket. Blocking with a timeout costs no CPU while the
    // daemon is quiet and still lets the task run `orbit_realtime_expire` on a regular tick — which
    // is the only thing that ever ends a stream, since a stream ends by *not* sending.
    struct timeval tv = { .tv_sec = 0, .tv_usec = 250 * 1000 };
    setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));

    return sock;
}

static void realtime_task(void *arg)
{
    (void)arg;

    for (;;) {
        if (s_sock < 0) {
            s_sock = open_socket();
            if (s_sock < 0) {
                // Retry rather than exit. The usual reason to fail here is that the interface is not
                // up yet, and a listener that gives up once at boot is a listener that never works
                // again until the next reboot.
                vTaskDelay(pdMS_TO_TICKS(2000));
                continue;
            }
            ESP_LOGI(TAG, "listening on UDP %d", ORBIT_REALTIME_PORT);
        }

        for (int burst = 0; burst < ORBIT_RT_MAX_PACKETS_PER_BURST; burst++) {
            struct sockaddr_in from = { 0 };
            socklen_t from_len = sizeof(from);
            const int len = recvfrom(s_sock, s_rx, sizeof(s_rx), 0,
                                     (struct sockaddr *)&from, &from_len);
            if (len < 0) {
                if (errno == EAGAIN || errno == EWOULDBLOCK) break;  // just quiet
                ESP_LOGW(TAG, "recvfrom failed: errno %d, reopening", errno);
                close(s_sock);
                s_sock = -1;
                break;
            }
            if (len > ORBIT_RT_BUFFER_SIZE) {
                // Truncated by the buffer, so the tail is missing and the pixel data cannot be
                // trusted. Counted and dropped whole rather than decoded as a short frame.
                count_dropped();
                continue;
            }

            // `sin_addr.s_addr` is stored **unmodified**, which is what `orbit_http.c`'s
            // `source_ip_str` documented as its one assumption: it prints the low byte as the first
            // octet. Network byte order puts 192 of 192.168.1.5 in the first byte on the wire, and
            // lwIP keeps it in the low byte of the word on this little-endian core, so the two agree.
            // No `ntohl` here — adding one would reverse the reported address.
            handle_packet(s_rx, (size_t)len, from.sin_addr.s_addr);
        }

        orbit_realtime_expire(now_ms());

        // The yield that carries over the Arduino build's `REALTIME_MAX_PACKETS_PER_POLL`. One tick,
        // because at 50 packets/sec a burst of 8 is 160 ms of traffic and 10 ms of latency on an
        // ambient frame is invisible, while an unbounded receive loop against a flood is the exact
        // shape of the bug this listener was written to remove.
        vTaskDelay(1);
    }
}

esp_err_t orbit_realtime_start(void)
{
    if (s_task != NULL) return ESP_OK;  // idempotent, as documented

    // Black, not whatever the BSS happened to hold. The first packet of a WARLS stream names only a
    // few pixels, and the rest of the frame goes to the strip alongside them.
    memset(s_frame, 0, sizeof(s_frame));

    // 4 KB: shallow, but `recvfrom` and the log formatting both live on it. Priority 4 — below the
    // render task (5) so a burst of packets can never delay the frame it is feeding, and level with
    // the relay poller, which is the other thing on this board that waits on a socket.
    if (xTaskCreate(realtime_task, "orbit_rt", 4096, NULL, 4, &s_task) != pdPASS) {
        ESP_LOGE(TAG, "could not start the realtime listener");
        s_task = NULL;
        return ESP_ERR_NO_MEM;
    }
    return ESP_OK;
}

bool orbit_realtime_listening(void)
{
    return s_sock >= 0;
}

#endif  // ESP_PLATFORM
