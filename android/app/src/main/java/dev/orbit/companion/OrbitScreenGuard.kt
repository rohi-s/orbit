package dev.orbit.companion

import android.content.Context
import android.util.Base64
import android.util.Log
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicInteger
import javax.crypto.Mac
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.PBEKeySpec
import javax.crypto.spec.SecretKeySpec
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The gate in front of a screen capture of *this phone* started from the laptop.
 *
 * The phone-side counterpart of `daemon/src/screenguard.rs`, and crypto-compatible with it by
 * construction: same derivation, same challenge shape, same encoding on the wire. The two files are
 * separate guards over separate screens, not two halves of one — see below.
 *
 * ## What this protects, and what it cannot
 *
 * Orbit can start a capture of the phone's screen on request from the laptop, with no interaction on the
 * phone. That is the useful part (mirroring the phone without picking it up) and it is exactly the
 * capability that must not be available to whoever happens to be sitting at the laptop.
 *
 * Three properties, each surviving a different failure:
 *
 * 1. **The device being captured holds the secret.** This guard protects the *phone's* screen; the laptop
 *    keeps its own copy of the same design for the laptop's. A passphrase held by the requesting side
 *    would be no protection once that side is compromised — it would just be a flag it could set. The
 *    consequence is that the phone's passphrase and the laptop's are unrelated secrets, and neither
 *    device can read or change the other's.
 *
 * 2. **The passphrase never crosses the link.** The laptop proves knowledge over a nonce challenge
 *    (`HMAC(key, nonce)`), so nothing replayable is transmitted and a recorded exchange is worth nothing
 *    afterwards. The link is already mutually authenticated TLS; this is the layer that says *who asked*
 *    rather than *which device asked*.
 *
 * 3. **A master switch, default off.** Remote-initiated capture is impossible until it is deliberately
 *    enabled here, on the phone, by someone holding the phone's passphrase. There is no message the
 *    laptop can send that enables it.
 *
 * What it cannot do: anyone with ADB access to this phone, or a `MediaProjection` grant obtained by
 * hand, can capture the screen without going through Orbit at all. This is not a claim to have secured
 * the display — it stops Orbit from being an easy silent path, which is the part Orbit is responsible
 * for. The mandatory capture notification is what makes capture non-silent regardless.
 *
 * It also does not protect the stored form against an attacker who already has this app's private data
 * directory (root, or a full device backup). PBKDF2 makes an offline guess slow; it does not make it
 * impossible.
 *
 * ## Why PBKDF2 and not a bare hash
 *
 * A passphrase people will actually type is guessable at speed if the stored form is cheap to test. The
 * stored form is `PBKDF2-HMAC-SHA256` over a random 16-byte salt at [ITERATIONS], which turns an offline
 * guess from microseconds into something measurable. It is not Argon2 — that would be better against a
 * GPU attacker — and the deliberate trade is one fewer dependency, matching the choice made on the
 * laptop side, for a threat model where the file is only readable by someone who is already root.
 *
 * ## Everything expensive is `suspend`
 *
 * [ITERATIONS] rounds cost 100-300 ms on this class of phone, and [verify] additionally *sleeps* on
 * purpose when guesses are failing. Both are far past the frame budget, so every function that derives a
 * key or waits out a backoff is a `suspend` function running on [Dispatchers.Default]; calling one from
 * the main thread is safe and will not block it. The cheap accessors ([hasPassphrase], [allowsRemote],
 * [challenge], [status]) are plain functions because they only touch `SharedPreferences` and
 * `SecureRandom`.
 *
 * ## No unlock cache on this side
 *
 * The laptop's `Guard` can hold a derived key in memory so that *it* can answer challenges. This phone
 * is only ever the device being captured, so it never answers anything: it verifies with the key it
 * already has on disk, and there is no state worth caching. Less to hold means less to leak, and one
 * fewer state ("entered this run") for the UI to explain.
 */
object OrbitScreenGuard {

    private const val TAG = "OrbitScreenGuard"

    /**
     * PBKDF2 rounds. Must equal `ITERATIONS` in `screenguard.rs`: the laptop derives the key from the
     * passphrase the user types *there*, using the count this phone sends in the challenge, and a
     * mismatch would show up only as an answer that is silently always wrong.
     */
    const val ITERATIONS = 210_000

    private const val SALT_LEN = 16
    private const val KEY_LEN = 32
    private const val NONCE_LEN = 32

    /** Failed attempts before each further attempt is delayed. See [verify]. */
    private const val FREE_ATTEMPTS = 3

    /** Cap on the backoff, so a locked-out user is not waiting minutes after fixing their typo. */
    private const val MAX_BACKOFF_MS = 8_000L

    private const val PREFS = "orbit-screenguard"

    /** Base64 salt. Absent means no passphrase has been set, which is not the same as an empty one. */
    private const val KEY_SALT = "salt"

    /** Base64 `PBKDF2(passphrase, salt)`. This is the HMAC key, and it is never compared directly. */
    private const val KEY_KEY = "key"

    /** Whether this phone allows the laptop to start a capture at all. */
    private const val KEY_ALLOW = "allow_remote"

    /**
     * What the laptop needs in order to answer.
     *
     * [salt] and [iterations] are not secret and must be sent: the laptop holds no derived key for this
     * phone, so it can only reproduce one from the passphrase the user types plus these two parameters.
     * Withholding them would not add secrecy — a salt is public by design — it would just make the
     * exchange impossible.
     */
    data class Challenge(
        val nonce: ByteArray,
        val salt: ByteArray,
        val iterations: Int,
    ) {
        // ByteArray gives identity equality in a data class, which is a footgun rather than a bug here;
        // spelled out so a future comparison does not quietly succeed on two distinct challenges.
        override fun equals(other: Any?): Boolean =
            other is Challenge &&
                nonce.contentEquals(other.nonce) &&
                salt.contentEquals(other.salt) &&
                iterations == other.iterations

        override fun hashCode(): Int =
            (nonce.contentHashCode() * 31 + salt.contentHashCode()) * 31 + iterations
    }

    /**
     * The nonce most recently issued, consumed by the matching [verify].
     *
     * One outstanding challenge, not a set: a queue of live nonces would let an attacker collect several
     * and spend them in parallel, which is the backoff in [verify] defeated. `@Volatile` because the
     * challenge is issued on whichever thread served the request and verified on a dispatcher thread.
     */
    @Volatile
    private var outstanding: ByteArray? = null

    private val failures = AtomicInteger(0)

    private val rng = SecureRandom()

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** Standard base64 with padding and no line breaks, which is what the Rust side's `STANDARD` emits. */
    private fun b64(bytes: ByteArray): String = Base64.encodeToString(bytes, Base64.NO_WRAP)

    private fun unb64(s: String?): ByteArray? =
        if (s.isNullOrEmpty()) null else runCatching { Base64.decode(s, Base64.DEFAULT) }.getOrNull()

    private fun random(n: Int): ByteArray = ByteArray(n).also { rng.nextBytes(it) }

    /**
     * `PBKDF2-HMAC-SHA256(passphrase, salt)`, 32 bytes.
     *
     * Public because the same derivation is the only way to check an answer produced anywhere else, and
     * because tests need to stand in for the laptop.
     *
     * Note the last argument of [PBEKeySpec] is a length in **bits**: passing 32 there instead of 256
     * yields a 4-byte key that verifies happily against itself and is worthless.
     */
    fun derive(passphrase: String, salt: ByteArray, iterations: Int = ITERATIONS): ByteArray {
        // An empty passphrase is refused here rather than handed to the provider.
        //
        // Android's PBKDF2 comes from a BouncyCastle-derived provider which throws
        // `IllegalArgumentException: password empty` — while the desktop JDK's SunJCE happily derives a key
        // from an empty password. So an empty field was not a wrong passphrase, it was an uncaught
        // exception: tapping "Allow laptop" with the box empty crashed the whole app. Verified from the
        // crash log, and it is the one place the two providers disagree in a way that matters.
        require(passphrase.isNotEmpty()) { "the passphrase is empty" }
        val spec = PBEKeySpec(passphrase.toCharArray(), salt, iterations, KEY_LEN * 8)
        try {
            return SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256").generateSecret(spec).encoded
        } finally {
            // Zeroes the copy the spec made. The String the caller holds is still immutable and
            // unclearable — that is a JVM fact, not something this can fix.
            spec.clearPassword()
        }
    }

    /** `HMAC-SHA256(key, nonce)`, the answer to a challenge. */
    fun respond(key: ByteArray, nonce: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key, "HmacSHA256"))
        return mac.doFinal(nonce)
    }

    fun hasPassphrase(ctx: Context): Boolean {
        val p = prefs(ctx)
        return !p.getString(KEY_SALT, null).isNullOrEmpty() && !p.getString(KEY_KEY, null).isNullOrEmpty()
    }

    fun allowsRemote(ctx: Context): Boolean = prefs(ctx).getBoolean(KEY_ALLOW, false)

    /**
     * Set or replace the passphrase. Requires the current one once set, so someone who picks the phone up
     * cannot rotate it out from under the owner.
     *
     * Suspending because it derives once to check [current] and once to store [new] — up to twice
     * [ITERATIONS], which is visible jank on the main thread.
     */
    suspend fun setPassphrase(ctx: Context, current: String?, new: String): Result<Unit> =
        withContext(Dispatchers.Default) {
            // Code points, not UTF-16 units, so a six-emoji passphrase is not rejected as three.
            if (new.codePointCount(0, new.length) < 6) {
                return@withContext failure("a passphrase needs at least 6 characters")
            }
            if (hasPassphrase(ctx)) {
                val cur = current
                    ?: return@withContext failure(
                        "a passphrase is already set; give the current one to change it"
                    )
                if (!matches(ctx, cur)) return@withContext failure("that is not the current passphrase")
            }
            val salt = random(SALT_LEN)
            val key = derive(new, salt)
            val ok = prefs(ctx).edit()
                .putString(KEY_SALT, b64(salt))
                .putString(KEY_KEY, b64(key))
                // commit, not apply: reporting success for a rotation that a process death then loses
                // would leave the user certain of a passphrase the phone has never seen.
                .commit()
            if (!ok) return@withContext failure("could not write the new passphrase to storage")
            // A nonce issued under the old key is dead weight: an answer derived from the old passphrase
            // would be checked against the new key and fail anyway, so drop it rather than leave a
            // challenge outstanding that can only ever be refused.
            outstanding = null
            Result.success(Unit)
        }

    /**
     * Does this passphrase match the stored one?
     *
     * Not public: callers outside get [setAllowRemote] and [verify], which cost a failure and a backoff
     * when wrong. An exposed predicate would be an unmetered oracle for guessing.
     */
    private fun matches(ctx: Context, passphrase: String): Boolean {
        // Cheap guard before any derivation: an empty guess cannot be right, and `derive` now refuses it
        // outright. Returning false keeps every caller on its normal "wrong passphrase" path.
        if (passphrase.isEmpty()) return false
        val p = prefs(ctx)
        val salt = unb64(p.getString(KEY_SALT, null)) ?: return false
        val key = unb64(p.getString(KEY_KEY, null)) ?: return false
        val got = derive(passphrase, salt)
        // Constant time: a byte-by-byte comparison leaks how much of a guess was right, which turns an
        // exponential search into a linear one. `MessageDigest.isEqual` is documented as time-constant.
        return MessageDigest.isEqual(got, key)
    }

    /**
     * Turn remote-initiated capture on or off. The master switch, and off until someone deliberately says
     * otherwise.
     *
     * Requires the passphrase even though it is called from this phone's own UI: without that, "hand me
     * your unlocked phone for a second" is enough to open the door permanently.
     */
    suspend fun setAllowRemote(ctx: Context, passphrase: String, allow: Boolean): Result<Unit> =
        withContext(Dispatchers.Default) {
            if (!hasPassphrase(ctx)) return@withContext failure("set a passphrase first")
            // Said separately from "wrong passphrase", because an empty box is a different mistake with a
            // different fix — and it is the one that used to crash the app rather than explain itself.
            if (passphrase.isEmpty()) {
                return@withContext failure("type the passphrase in the box above first")
            }
            if (!matches(ctx, passphrase)) return@withContext failure("wrong passphrase")
            if (!prefs(ctx).edit().putBoolean(KEY_ALLOW, allow).commit()) {
                return@withContext failure("could not write the switch to storage")
            }
            if (!allow) {
                // Closing the switch must slam the door on a request already in flight, not merely on the
                // next one.
                outstanding = null
            }
            Result.success(Unit)
        }

    /**
     * Issue a challenge for the laptop, which wants to capture this phone's screen.
     *
     * Cheap on purpose — 32 bytes from `SecureRandom` and nothing else — so it stays a plain function and
     * the switch check happens before any work at all.
     */
    fun challenge(ctx: Context): Result<Challenge> {
        if (!allowsRemote(ctx)) {
            return failure(
                "this phone does not allow the laptop to start a capture; turn it on here first"
            )
        }
        if (!hasPassphrase(ctx)) return failure("no passphrase is set on this phone")
        val salt = unb64(prefs(ctx).getString(KEY_SALT, null))
            ?: return failure("stored salt is unreadable")
        val nonce = random(NONCE_LEN)
        outstanding = nonce
        return Result.success(Challenge(nonce = nonce, salt = salt, iterations = ITERATIONS))
    }

    /**
     * Check the laptop's answer to the outstanding challenge.
     *
     * The nonce is consumed whether or not the answer is right, so a wrong guess cannot be retried
     * against the same challenge — otherwise the backoff below could be sidestepped by trying again with
     * a fresh guess against a nonce the attacker has already seen, and the delay would only ever cost
     * them the round trip they were making anyway.
     *
     * Suspending because of [backoff]: the wait is the point, and a bounded sleep on the main thread is
     * an ANR rather than a deterrent.
     */
    suspend fun verify(ctx: Context, answer: ByteArray): Result<Unit> =
        withContext(Dispatchers.Default) {
            if (!allowsRemote(ctx)) {
                return@withContext failure("remote-initiated capture is switched off on this phone")
            }
            backoff()
            // Read-and-clear before anything can fail, so no path leaves the nonce spendable twice.
            val nonce = outstanding ?: return@withContext failure(
                "no challenge is outstanding; ask again"
            )
            outstanding = null
            val key = unb64(prefs(ctx).getString(KEY_KEY, null))
                ?: return@withContext failure("stored key is unreadable")
            if (!MessageDigest.isEqual(respond(key, nonce), answer)) {
                failures.incrementAndGet()
                return@withContext failure("the passphrase answer was wrong")
            }
            failures.set(0)
            Result.success(Unit)
        }

    /**
     * Wait out the current backoff.
     *
     * `delay` rather than `Thread.sleep`: it holds the caller up without pinning a dispatcher thread, and
     * the shape matches the Rust side exactly — 250 ms doubling per failure past [FREE_ATTEMPTS], capped
     * at [MAX_BACKOFF_MS]. The shift is clamped at 6 so it cannot overflow if the counter runs away.
     */
    private suspend fun backoff() {
        val f = failures.get()
        if (f <= FREE_ATTEMPTS) return
        val over = (f - FREE_ATTEMPTS).coerceAtMost(6)
        val ms = (250L shl over).coerceAtMost(MAX_BACKOFF_MS)
        Log.w(TAG, "delaying a screen-capture attempt: failures=$f delay_ms=$ms")
        delay(ms)
    }

    /**
     * State for the UI and for the capability report. Deliberately says nothing a caller could not
     * already learn by trying — no salt, no key, no hint about the passphrase beyond whether one exists.
     */
    fun status(ctx: Context): JsonObject = buildJsonObject {
        put("passphrase_set", hasPassphrase(ctx))
        put("allow_remote", allowsRemote(ctx))
        put("failed_attempts", failures.get())
        put(
            "note",
            "this guard protects THIS PHONE's screen against a capture started by the laptop. " +
                "The laptop has its own guard, with its own passphrase, for the laptop's screen."
        )
    }

    private fun <T> failure(message: String): Result<T> = Result.failure(IllegalStateException(message))
}
