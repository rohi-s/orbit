# Orbit's Matter node for the ESP32-C3.
#
# Modelled on `esp-matter/examples/light/CMakeLists.txt`, trimmed to the one target we build for. The
# per-target if/elseif ladder in the original picks a device_hal directory; there is only one board
# here, so it is stated outright rather than derived.
#
# `-Os` on both C and C++ is not cosmetic: esp-matter's own examples ship it, and it is part of what
# takes the image from 1600 KiB to 1480 KiB. See the budget in README.md — the lean flags are the
# difference between ~70 KiB and ~190 KiB of headroom in a 1920 KiB slot.
cmake_minimum_required(VERSION 3.16)

if(NOT DEFINED ENV{ESP_MATTER_PATH})
    message(FATAL_ERROR "ESP_MATTER_PATH is unset — source ~/esp/orbit-matter-env.sh first. "
                        "That script also puts the Python 3.12 shim on PATH, which IDF v6.0.2 needs "
                        "here because Fedora's python3 is 3.14 and detect_python.sh stops at 3.13.")
endif()

set(ESP_MATTER_PATH $ENV{ESP_MATTER_PATH})
set(MATTER_SDK_PATH ${ESP_MATTER_PATH}/connectedhomeip/connectedhomeip)
set(ENV{ESP_MATTER_DEVICE_PATH} ${ESP_MATTER_PATH}/device_hal/device/esp32c3_devkit_m)

set(PROJECT_VER "0.1")
set(PROJECT_VER_NUMBER 1)

include($ENV{IDF_PATH}/tools/cmake/project.cmake)
include(${ESP_MATTER_PATH}/examples/common/cmake_common/components_include.cmake)
include($ENV{ESP_MATTER_DEVICE_PATH}/esp_matter_device.cmake)

set(EXTRA_COMPONENT_DIRS
    "${ESP_MATTER_PATH}/examples/common"
    "${MATTER_SDK_PATH}/config/esp32/components"
    "${ESP_MATTER_PATH}/components"
    "${ESP_MATTER_PATH}/device_hal/device"
    ${extra_components_dirs_append})

project(orbitmatter)

idf_build_set_property(CXX_COMPILE_OPTIONS "-std=gnu++17;-Os;-DCHIP_HAVE_CONFIG_H;-Wno-overloaded-virtual" APPEND)
idf_build_set_property(C_COMPILE_OPTIONS "-Os" APPEND)
# RISC-V: project_include.cmake sets -Wno-format but leaves the flags that depend on -Wformat, which
# then warn as errors. Copied from the example rather than rediscovered.
idf_build_set_property(COMPILE_OPTIONS "-Wno-format-nonliteral;-Wno-format-security" APPEND)
