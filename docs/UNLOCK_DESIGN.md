# Unlocking the laptop with the phone's fingerprint

Design and security argument, written 2026-09-07 before the transport and the phone side were built, so
the reasoning can be argued with before it is depended on. The cryptographic core exists and is tested
(`daemon/src/auth/unlock.rs`, 9 tests); nothing is wired to PAM yet and **nothing changes how this laptop
unlocks until the user installs one line of PAM configuration themselves.**

## What the user asked for

> *"can my phone fingerprint be used to unlock the laptop from lock state?"* … *"we will keep it under
> same wifi network"* … *"no cable dependency, needs to be wireless"* … *"i want the pop up on my phone
> (like you see pair with buds pop up on phone) that says login requested, do you want to grant it …
> then if i click yes, it asks for fingerprint"*

So: wireless, LAN proximity is acceptable as the bound, an explicit prompt before the biometric, and the
fingerprint as the final gate.

## The shape

```
   locked screen
        │  PAM (pam_exec) runs a small helper
        ▼
   helper: generate a 32-byte nonce  ────────────►  daemon (untrusted relay)
        │                                                │  existing mutual-TLS session
        │                                                ▼
        │                                          phone: full-screen prompt
        │                                                │  "Unlock rohi-s?"  [Deny] [Allow]
        │                                                ▼
        │                                          BiometricPrompt (fingerprint)
        │                                                │
        │                                          sign(domain ‖ nonce) with a
        │                                          hardware-backed, non-exportable,
        │                                          fingerprint-gated P-256 key
        ▼                                                │
   helper: verify against /etc/orbit/unlock.pub  ◄────────┘
        │
        └─► exit 0  →  PAM succeeds
```

## Why this is safe, stated as properties rather than reassurance

**1. The daemon is untrusted transport, and that is the point.** It never holds anything that could
unlock the screen. The private key is in the phone's TEE/StrongBox, non-exportable, and gated on a
fingerprint. So the interesting attacker — malware already running as the user while the screen is
locked — can relay messages and nothing else. That case matters: without this property, such malware
could unlock the screen and hand a physical attacker a live session.

This is why the design is a signature scheme and not a "the phone says yes" message. **An approval that
can be forged by whatever is asking for it is not an approval.**

**2. The verifier generates the nonce.** Never the daemon, never the phone. A signature over a value the
attacker chose proves nothing; a signature the attacker has already seen can be replayed. 32 bytes from
the system CSPRNG, and `Challenge::new` returns an error rather than falling back to anything weaker —
a predictable nonce silently reduces the whole scheme to property 1 being false.

**3. The public key lives where the user's own processes cannot rewrite it.** `/etc/orbit/unlock.pub`,
root-owned, installed once by the user with `sudo`. If it lived under `$HOME`, malware running as the
user could enrol its own key and unlock the screen — which would undo property 1 entirely.

**4. The challenge expires, and one nonce means one attempt.** 45 seconds: long enough to pick up a
phone and touch a sensor, short enough that an unanswered prompt does not leave a usable token on a
locked machine. Consumed whether the attempt succeeded or failed.

**5. The signed message is domain-separated.** `orbit-unlock-v1\0` ‖ nonce, so a signature made for
unlocking can never be replayed as a signature made for anything else this key is asked to do. There is
a test asserting the bare nonce is *not* the signed message.

**6. The key is pinned to P-256, by matching the SPKI prefix byte for byte** rather than parsing
generically. A general parser would pull the bit string out of a P-384 or RSA key and hand it to a
verifier expecting P-256; "wrong curve, accepted anyway" is not a failure mode worth risking to save
twenty bytes of constant.

**7. Password always still works.** The PAM line is `sufficient`, never `required` or `requisite`. A lost
or flat phone must not be a lost laptop.

## What LAN proximity does and does not buy

The user accepted "same Wi-Fi" as the bound. Being precise about what that means:

* The phone must be on the LAN **and** complete a mutually-authenticated TLS handshake with the
  certificate this laptop has pinned. So it is not "any device on the network" — it is *that phone*.
* An attacker on the same LAN cannot unlock anything. The most they can do is cause a prompt to appear
  on the user's phone, which is a nuisance, not a bypass — and a rate limit makes it a small one.
* It is **weaker than physical proximity.** A phone left at home on the same network as a stolen laptop
  could be prompted, and a user who taps and touches the sensor without reading would grant it. The
  prompt therefore has to name what is being unlocked, and the phone-side text is part of the security
  design, not decoration.

**Bluetooth proximity was investigated and is not available today**: only earbuds are paired
(`Epic S1`, `Bubble 3.0`); the phone itself has never been Bluetooth-paired with this laptop. Adding it
would mean a pairing the user does not currently have. The device also reports **no BLE peripheral
mode**, so the phone cannot advertise for the laptop to range against — see `NEW_PHONE_SURVEY.md` §3.
Filed as a possible strengthening rather than a prerequisite.

## Why `pam_exec` and a small helper, not a PAM module

A PAM module is loaded into whatever authenticates — including, if misconfigured, `sudo` and `login`. A
bug in one is a privilege escalation. `pam_exec` runs an ordinary program whose only output that matters
is its exit status, which is a far smaller thing to get right and a far easier thing to audit.

The helper does the nonce generation and the verification itself. It talks to the daemon only to reach
the phone, so the daemon's trust level does not matter (property 1).

**The PAM configuration will not be installed by Orbit.** It goes only in the *screensaver* stack, never
in `login` or `sudo`, and a wrong PAM file can lock a person out of their own machine. It will be handed
over as one line with instructions to test it with a root shell already open.

## Status

- [x] Challenge/response core with 9 tests, including replay, wrong-key, tampered-signature,
      expired-but-valid, and wrong-curve cases (`daemon/src/auth/unlock.rs`)
- [x] The phone's key: hardware-backed P-256, `setUserAuthenticationRequired(true)` with a **0-second**
      timeout so every signature needs a fresh fingerprint, `setInvalidatedByBiometricEnrollment(true)`
      so adding a finger destroys it, StrongBox requested with a TEE fallback
      (`android/.../OrbitUnlockKey.kt`, 6 tests)
- [x] Android: full-screen prompt and the `BiometricPrompt` signing flow
- [x] Daemon plugin to relay a challenge to the phone (`daemon/src/plugin/unlock.rs`)
- [x] `orbitctl unlock enroll` / `status`
- [x] The helper binary — installed at `/usr/local/bin/orbit-unlock-helper`, root-owned
- [x] PAM line, **installed** 2026-09-08:
      `auth sufficient pam_exec.so quiet /usr/local/bin/orbit-unlock-helper` in `/etc/pam.d/gdm-password`
- [x] Rate limiting — 3 prompts per 60 s, and a backoff after 5 unanswered in a row

**This list was stale and said the opposite.** Every box above was unchecked until 2026-09-21, long
after the work was done and the PAM line installed; `orbitctl unlock status` reported "enrolled and
trusted" the whole time. It was corrected while looking for something else — whether the phone could
raise an unlock prompt for screen mirroring — and the wrong answer would have been "no, the feature
is unfinished", taken straight from this file. A checklist nobody ticks is worse than no checklist,
because it is read as evidence.

### Two bugs already caught in the crossing between languages

Both were in the same place — the boundary where a Rust verifier and a Kotlin signer have to agree — and
both would have failed *silently*, reporting "the phone's signature did not verify", which reads exactly
like an attack rather than like a typo.

**`ring` verifies ECDSA against the raw EC point, not an X.509 `SubjectPublicKeyInfo`.** The first
version passed Android's encoding straight through, and *every rejection test passed while nothing
worked*. Only a round trip with a real keypair caught it. The parser now also pins the curve by matching
the SPKI prefix byte for byte, so a P-384 or RSA key cannot be read as P-256.

**The domain separator ends in a NUL, and a NUL is invisible.** Getting it into Kotlin source at all
tripped a tool guard twice; the version that landed then had `("a" + "\u0000")` written without the
parentheses, which in Kotlin binds `.toByteArray()` to the escape alone and makes the whole thing a
`String`. There is now a test asserting the 16 bytes explicitly rather than by reusing the constant, so
changing the constant fails the test instead of following it.
