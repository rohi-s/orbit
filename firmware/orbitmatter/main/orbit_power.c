#include "orbit_power.h"

#include <stddef.h>

uint32_t orbit_power_estimate_ma(const uint8_t *frame_rgb, uint16_t count, uint8_t brightness)
{
    if (frame_rgb == NULL || count == 0) return 0;

    // Sum of every channel across the frame. 99 LEDs * 3 * 255 = 75,735, so this cannot overflow 32
    // bits even for a strip hundreds of times longer.
    uint32_t channel_sum = 0;
    for (uint16_t i = 0; i < count; i++) {
        channel_sum += frame_rgb[i * 3 + 0];
        channel_sum += frame_rgb[i * 3 + 1];
        channel_sum += frame_rgb[i * 3 + 2];
    }

    // A pixel at full white is 3*255 of channel_sum and draws ORBIT_LED_MA_FULL_WHITE. Brightness
    // scales it linearly, as it does on the wire (the driver multiplies the pixel values).
    //
    // Ordered to keep precision: multiply before dividing. The largest intermediate here is
    // 75,735 * 55 * 255 = 1.06e9, which fits in uint32_t with room to spare, and dividing first would
    // throw away the whole answer for a dim frame.
    uint32_t lit_ma = (channel_sum * ORBIT_LED_MA_FULL_WHITE * brightness) / (765u * 255u);

    // The controllers draw whether or not the LED is lit, so this does not scale with brightness.
    uint32_t idle_ma = ((uint32_t)count * ORBIT_LED_IDLE_MA_X100) / 100u;

    return lit_ma + idle_ma;
}

uint8_t orbit_power_limit(const uint8_t *frame_rgb, uint16_t count, uint8_t wanted, uint32_t budget_ma)
{
    if (frame_rgb == NULL || count == 0) return wanted;

    uint32_t at_wanted = orbit_power_estimate_ma(frame_rgb, count, wanted);
    if (at_wanted <= budget_ma) return wanted;  // fits; must not dim what was never going to overrun

    uint32_t idle_ma = ((uint32_t)count * ORBIT_LED_IDLE_MA_X100) / 100u;
    if (idle_ma >= budget_ma) {
        // Even dark, the strip is over budget. A misconfiguration rather than a frame problem, but it
        // must clamp to 0 rather than underflow into a huge brightness — which is precisely the
        // direction that would burn something.
        return 0;
    }

    uint32_t lit_at_wanted = at_wanted - idle_ma;
    if (lit_at_wanted == 0) return wanted;

    // Brightness scales the lit portion linearly, so the largest that fits is a straight proportion.
    // 64-bit for the intermediate: budget can be several thousand mA and `wanted` up to 255, and the
    // product would be tight in 32 bits on a longer strip.
    uint64_t allowed = ((uint64_t)(budget_ma - idle_ma) * wanted) / lit_at_wanted;
    return allowed > 255 ? 255 : (uint8_t)allowed;
}
