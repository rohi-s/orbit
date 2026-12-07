# hub/ — code that runs on `orbit-hub` (192.168.1.10)

The voice companion and its services. **This directory is the source of truth**; `/opt/orbit-voice/`
and `/etc/systemd/system/orbit-*.service` on the hub are deployed copies of it.

Until 2026-09-26 it was the other way round: this code existed only on the hub, outside any
repository, and its entire history was six hand-made `.bak` files. Every change that week — including
three that shipped broken — was a patch against a live file. If the hub's disk had failed, the voice
companion would have gone with it.

## Deploying

```sh
rsync -a --exclude venv/ --exclude models/ --exclude '*.db' hub/orbit-voice/ youruser@192.168.1.10:/opt/orbit-voice/
ssh youruser@192.168.1.10 'cd /opt/orbit-voice && bash run_tests.sh && sudo systemctl restart orbit-wake'
```

`run_tests.sh` exits non-zero on any failure and is the gate: it exists because two test suites once
"passed" by erroring out before their first assertion.

## Not tracked here

`venv/`, `models/` (ONNX wake models, regenerable), `*.db` (runtime data), `*.bak*`.
