# `relay_bridge.c` and `relay_state_parse.c` are plain C with no Matter include — that is deliberate,
# and `test/test_relay_state_parse.c` compiles the parser on the laptop because of it.
idf_component_register(
    SRCS "app_main.c" "matter_endpoints.cpp" "relay_bridge.c" "relay_state_parse.c" "fan_map.c" "orbit_state.c" "orbit_power.c" "orbit_led.c" "orbit_http.c" "orbit_color.c" "orbit_realtime.c" "orbit_ui.c" "orbit_effects.c" "orbit_mdns.c" "orbit_persist.c"
    INCLUDE_DIRS "."
    PRIV_INCLUDE_DIRS "${ESP_MATTER_PATH}/examples/common/utils"
)

target_compile_options(${COMPONENT_LIB} PRIVATE "-DCHIP_HAVE_CONFIG_H")
