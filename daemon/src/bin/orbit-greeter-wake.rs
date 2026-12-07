//! Press Escape, then Space, on a virtual keyboard — and nothing else, ever.
//!
//! ## Why this exists
//!
//! Waking the laptop from the phone gets you a machine you cannot get into. GNOME raises the lock
//! shield but does not show the password entry until some input arrives, and the PAM conversation —
//! which is where `orbit-unlock-helper` relays a challenge to the phone — only starts when that entry
//! appears. So the fingerprint prompt never fires, and the one thing that could produce the needed
//! input is Orbit's own trackpad, which goes through Mutter's RemoteDesktop and is reaped by the
//! shield (`stream/input.rs` documents that: `Session creation inhibited`). The user's description
//! was exact: *"this only works with keyboard that is physically there or mouse, not remotely."*
//!
//! `/dev/uinput` is below the compositor. A key emitted here is indistinguishable from one typed on
//! the USB keyboard, lock screen included, because it *is* the same evdev path.
//!
//! ## Why it is safe, stated as properties rather than reassurance
//!
//! * **It does not authenticate anything and cannot.** It wakes the greeter; PAM still runs, and the
//!   unlock still needs a fresh fingerprint on enrolled hardware verified against
//!   `/etc/orbit/unlock.pub`. This is the opposite of the mistake made earlier on 2026-09-21, where
//!   `ScreenSaver.SetActive(false)` was assumed to raise a prompt and was measured to unlock the
//!   session outright with no proof of anything. See GOTCHAS.
//! * **It takes no arguments and reads no environment.** `main` ignores `argv` completely. There is
//!   no keycode to pass, so there is no keycode to smuggle — the two it can emit are compiled in.
//! * **The virtual device declares only those two keys.** `UI_SET_KEYBIT` is called for `KEY_ESC` and
//!   `KEY_SPACE` and nothing else, so the kernel itself will reject any other code even if this
//!   program were altered to try. The capability granted is therefore exactly "press Escape and
//!   Space", which is what anyone standing at the machine already has.
//! * **The device is destroyed before exit**, so nothing persists to be driven later.
//!
//! Installed setuid-root, following `orbit-unlock-helper`: a small program in a system path, run with
//! privilege, whose whole argument is that it is small enough to audit.

use std::os::fd::AsRawFd;

const UINPUT_PATH: &str = "/dev/uinput";

// linux/uinput.h. UINPUT_IOCTL_BASE is 'U' (0x55).
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
// _IOW('U', 3, struct uinput_setup) — uinput_setup is 92 bytes: input_id(8) + name[80] + u32.
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
// _IOW('U', 100, int) and _IOW('U', 101, int).
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const SYN_REPORT: u16 = 0x00;

/// The only two codes this program can emit. Escape dismisses whatever the shield is showing; Space
/// then raises the entry. Exactly the sequence the user performs by hand.
const KEY_ESC: u16 = 1;
const KEY_SPACE: u16 = 57;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    kind: u16,
    code: u16,
    value: i32,
}

fn fail(what: &str) -> ! {
    // stderr, not a log file: this runs from a daemon that captures it, and a privileged helper that
    // writes to a path of its own choosing is a larger program than this one wants to be.
    eprintln!("orbit-greeter-wake: {what}: {}", std::io::Error::last_os_error());
    std::process::exit(1);
}

fn emit(fd: libc::c_int, kind: u16, code: u16, value: i32) {
    let ev = InputEvent { tv_sec: 0, tv_usec: 0, kind, code, value };
    let n = unsafe {
        libc::write(
            fd,
            std::ptr::addr_of!(ev).cast::<libc::c_void>(),
            std::mem::size_of::<InputEvent>(),
        )
    };
    if n != std::mem::size_of::<InputEvent>() as isize {
        fail("write");
    }
}

/// One key, pressed and released, each followed by a SYN_REPORT.
///
/// The report after *each* of press and release matters: without it the compositor sees a key that
/// went down and never came up, which on a lock screen is the difference between waking it and
/// jamming a modifier.
fn tap(fd: libc::c_int, code: u16) {
    emit(fd, EV_KEY, code, 1);
    emit(fd, EV_SYN, SYN_REPORT, 0);
    std::thread::sleep(std::time::Duration::from_millis(24));
    emit(fd, EV_KEY, code, 0);
    emit(fd, EV_SYN, SYN_REPORT, 0);
}

fn main() {
    // argv is deliberately not read. See the module note.
    let file = match std::fs::OpenOptions::new().write(true).open(UINPUT_PATH) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("orbit-greeter-wake: cannot open {UINPUT_PATH}: {e}");
            eprintln!("  it is root-owned; this program is meant to be installed setuid-root.");
            std::process::exit(1);
        }
    };
    let fd = file.as_raw_fd();

    unsafe {
        if libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_int) < 0 {
            fail("UI_SET_EVBIT");
        }
        for code in [KEY_ESC, KEY_SPACE] {
            if libc::ioctl(fd, UI_SET_KEYBIT, code as libc::c_int) < 0 {
                fail("UI_SET_KEYBIT");
            }
        }

        let mut name = [0u8; 80];
        let label = b"Orbit greeter wake";
        name[..label.len()].copy_from_slice(label);
        let setup = UinputSetup {
            // BUS_VIRTUAL (0x06). A made-up vendor/product so the device is identifiable in
            // `libinput list-devices` rather than masquerading as real hardware.
            id: InputId { bustype: 0x06, vendor: 0x4f52, product: 0x4257, version: 1 },
            name,
            ff_effects_max: 0,
        };
        if libc::ioctl(fd, UI_DEV_SETUP, std::ptr::addr_of!(setup)) < 0 {
            fail("UI_DEV_SETUP");
        }
        if libc::ioctl(fd, UI_DEV_CREATE) < 0 {
            fail("UI_DEV_CREATE");
        }
    }

    // udev has to notice the device and the compositor has to open it before anything written here
    // is read by anyone. Without this the keys are emitted into a device nobody is listening to yet,
    // which looks exactly like the feature not working.
    std::thread::sleep(std::time::Duration::from_millis(220));

    tap(fd, KEY_ESC);
    std::thread::sleep(std::time::Duration::from_millis(120));
    tap(fd, KEY_SPACE);
    std::thread::sleep(std::time::Duration::from_millis(60));

    unsafe {
        libc::ioctl(fd, UI_DEV_DESTROY);
    }
}
