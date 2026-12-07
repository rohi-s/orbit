# Secrets in this repository

Nothing in this repository is a credential, and the published history has never contained one.
This file records how that is kept true.

## What is never committed

`.gitignore` holds these, and they are the first section of it so they cannot drift to the bottom
and be lost in an edit:

* `docs/password.txt` — lock-screen PINs
* `**/secrets.h`, `**/secrets.env` — Wi-Fi and OTA passwords for the firmware
* keys, certificates and keystores (`*.pem`, `*.key`, `*.jks`, `*.keystore`, `local.properties`)
* `tools/local.env` — host-specific addresses
* raw flash dumps (`firmware/**/backup-*.bin`, `firmware/orbitnode/backup/*.bin`)

The flash dumps matter more than they look. A full-chip image taken after a board has joined a
network contains whatever the firmware persisted to NVS, the Wi-Fi password included, and a binary
cannot be scrubbed — only withheld.

## How the firmware gets its credentials

Each sketch expects a `secrets.h` beside it, copied from the `secrets.h.example` next to it:

```c
#if __has_include("secrets.h")
#include "secrets.h"
#else
#error "secrets.h is missing: copy secrets.h.example to secrets.h and fill it in"
#endif
```

The `#error` is deliberate. An earlier version fell back to a compiled-in default when `secrets.h`
was absent, which meant a board could silently ship with a known password. Failing the build is the
only behaviour that cannot be ignored by accident.

## Host-specific values

Addresses, interface names and logins are not secrets, but they are nobody else's business and they
make the project look like it only runs here. They come from the environment with neutral defaults:
copy `tools/local.env.example` to `tools/local.env` and set `ORBIT_HUB`, `ORBIT_ESP`, `ORBIT_WLED`,
`WIFI_IF`. Documentation uses placeholder addresses and `de:ad:be:ef:…` MAC addresses throughout.

## Before adding anything

Ask whether the file would still be safe if a stranger read it. If the answer depends on the
repository staying private, it belongs in `.gitignore` and in the list above.
