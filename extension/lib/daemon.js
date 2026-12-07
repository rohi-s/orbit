/**
 * D-Bus client for orbitd.
 *
 * The extension is UI only (PROJECT_PLAN §1.1). Everything here is a thin proxy —
 * if a value looks wrong, check `orbitctl` first: it speaks the same interface, so
 * agreement means the bug is in the daemon and disagreement means it is in here.
 *
 * **Every method the extension calls must appear in XML below.** A method missing from
 * the introspection data does not produce "no such method" — `makeProxyWrapper` simply
 * never creates the `<Name>Remote` function, so the call fails as
 * `this._proxy.FooRemote is not a function`, which reads like an extension bug rather
 * than a stale interface. This has already cost time once; the fix is always to add the
 * method here.
 *
 * Methods marked "(!)" below are declared *before* the daemon implements them, on purpose.
 * That is safe and is the correct shape for a two-sided project (§1.3): a declared-but-
 * absent method answers `UnknownMethod` at call time, `call()` resolves `null`, and each
 * UI surface renders a stated reason instead of a blank. Do not remove them to "clean up"
 * — removing one turns a clear null into the confusing TypeError above.
 */
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const NAME = 'dev.orbit.Daemon';
const PATH = '/dev/orbit/Daemon';
const IFACE = 'dev.orbit.Daemon1';

const XML = `
<node>
  <interface name="dev.orbit.Daemon1">
    <method name="Ping"><arg type="s" direction="out"/></method>
    <method name="Capabilities"><arg type="s" direction="out"/></method>
    <method name="Limitations"><arg type="as" direction="out"/></method>
    <method name="ProbeLinks"><arg type="s" direction="out"/></method>
    <method name="LinkVerdicts"><arg type="a(sss)" direction="out"/></method>
    <method name="Plugins"><arg type="a(ssss)" direction="out"/></method>
    <method name="CostReport"><arg type="s" direction="out"/></method>
    <method name="PluginSnapshot"><arg type="s" direction="out"/></method>
    <method name="Announce"><arg type="s" direction="out"/></method>
    <method name="Peers"><arg type="a(ssss)" direction="out"/></method>
    <method name="ProtocolSelfTest"><arg type="s" direction="out"/></method>
    <method name="Sessions"><arg type="a(ss)" direction="out"/></method>
    <method name="ClipboardPush">
      <arg type="s" direction="in"/><arg type="b" direction="out"/>
    </method>
    <!-- A copied image, handed over as a path rather than bytes: a screenshot is megabytes and
         D-Bus is the wrong pipe for that. The extension writes the file, the daemon reads it. -->
    <method name="ClipboardIngestImage">
      <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="out"/>
    </method>
    <method name="ClipboardHistory"><arg type="s" direction="out"/></method>
    <method name="ClipboardClear"><arg type="u" direction="out"/></method>
    <!-- Index is into the daemon's own history order, newest first, which is the order
         ClipboardHistory returns. So a row's position in the menu IS its index; do not
         sort the list before using a row index against this call.
         NB: no backticks anywhere in this XML - it is a template literal, and a backtick
         inside it silently terminates the string. That exact mistake cost a load-time
         SyntaxError here once, and node --check does not catch it because the result is
         still parseable JavaScript, just not the string you meant. -->
    <method name="ClipboardSetPinned">
      <arg type="u" direction="in"/><arg type="b" direction="in"/>
      <arg type="b" direction="out"/>
    </method>
    <!-- T7/T8: notification surface. JSON array of PROTOCOL.md op:"post" bodies plus the
         laptop-assigned "class" field. "action" is one of dismiss|activate|action|reply;
         "value" carries the action index (as a string) or the reply text, because the
         signature is (s,s,s). A failure arrives as a D-Bus error whose message is the
         reason, so call() resolves null and the reason is already in the journal. -->
    <method name="Notifications"><arg type="s" direction="out"/></method>
    <method name="NotificationAction">
      <arg type="s" direction="in"/><arg type="s" direction="in"/>
      <arg type="s" direction="in"/><arg type="b" direction="out"/>
    </method>
    <!-- Sticky notes, shared with the phone (BACKLOG #31). Notes returns a JSON document, not an
         array: {notes: [...], tombstones: n, file: "..."} - reading it as an array yields an empty
         list and a menu that says there are no notes while orbitctl prints several, which is the
         same shape of bug MediaSessions had. Every mutating method answers {ok: true, ...} or
         {ok: false, error: "sentence"}, and the sentence is worth showing verbatim: it is where the
         8 KB note cap and the ambiguous-id refusal are explained.
         NoteEdit is declared and not called - see the note at the top of this file about methods
         declared ahead of a caller. Editing a multi-line note through a single-line field would
         flatten it, so lib/notesmenu.js deliberately only creates.
         NotePin is not cosmetic: the daemon posts every pinned note as a persistent desktop
         notification, so pinning IS what puts a note on this desktop. NoteDelete writes a
         tombstone, which removes the note from the phone as well and permanently - so it needs a
         confirm in any UI that offers it. Ids may be given as an id or a unique text fragment;
         anything ambiguous is refused rather than guessed. -->
    <method name="Notes"><arg type="s" direction="out"/></method>
    <method name="NoteAdd">
      <arg type="s" direction="in"/><arg type="s" direction="out"/>
    </method>
    <method name="NoteEdit">
      <arg type="s" direction="in"/><arg type="s" direction="in"/>
      <arg type="s" direction="out"/>
    </method>
    <method name="NoteDelete">
      <arg type="s" direction="in"/><arg type="s" direction="out"/>
    </method>
    <method name="NotePin">
      <arg type="s" direction="in"/><arg type="b" direction="in"/>
      <arg type="s" direction="out"/>
    </method>
    <!-- T6: media. JSON array of PROTOCOL.md op:"state" sessions. "value" is ms for seek
         and an absolute volume index for volume, stringified for the same reason as above.
         An empty key addresses whichever session is currently playing. -->
    <method name="MediaSessions"><arg type="s" direction="out"/></method>
    <method name="MediaCommand">
      <arg type="s" direction="in"/><arg type="s" direction="in"/>
      <arg type="s" direction="in"/><arg type="b" direction="out"/>
    </method>
    <!-- The house. EspState is the *measured* relay/fan state with an available flag and a
         source field saying whether it was measured or assumed; EspCommand takes a kind and a
         value. Use relay-on / relay-off, never plain relay: those are absolute and idempotent, so a
         switch that already agrees with the wall costs nothing and cannot invert, whereas the bare
         relay kind is a toggle and a UI with a known state must never guess. The daemon enforces the
         firmware's inrush stagger on its side, so two taps in the same second are serialised there
         rather than here - do not add a second delay in the UI on top of it. -->
    <method name="EspState"><arg type="s" direction="out"/></method>
    <method name="EspCommand">
      <arg type="s" direction="in"/><arg type="i" direction="in"/>
      <arg type="b" direction="out"/>
    </method>
    <!-- Room profiles: one named scene driving lights and fan together. ApplyProfile returns a
         human sentence rather than a bool, so it is worth showing verbatim. -->
    <method name="Profiles"><arg type="s" direction="out"/></method>
    <method name="ApplyProfile">
      <arg type="s" direction="in"/><arg type="s" direction="out"/>
    </method>
    <!-- The LED strip's source selector. LightSources carries the whole picture: what is driving
         the strip now, what was asked for, and a per-source availability flag with a reason for
         anything that cannot be selected. Render the reason; never hide the row. -->
    <method name="LightSources"><arg type="s" direction="out"/></method>
    <method name="LightSource">
      <arg type="s" direction="in"/><arg type="s" direction="out"/>
    </method>
    <!-- Strip brightness, 0-255, and this laptop's master volume as a 0.0-1.0 fraction.
         DeskMediaMasterVolume takes the same fraction, NOT a percentage - orbitctl divides by 100
         before calling, which is the tell. MasterVolume is the read side and is newer than the write
         side by months: nothing could draw a volume slider in the right place before it existed. -->
    <method name="LightBrightness">
      <arg type="u" direction="in"/><arg type="b" direction="out"/>
    </method>
    <method name="MasterVolume"><arg type="s" direction="out"/></method>
    <!-- Mute without touching the level. Separate from DeskMediaMasterVolume, which unmutes as
         a side effect because setting a level on a muted sink changes a number nobody can hear.
         Muting is not part of routing: sending this laptop's sound to the phone captures the
         sink MONITOR, which keeps working while the speakers are muted. -->
    <method name="SetMasterMute">
      <arg type="b" direction="in"/><arg type="b" direction="out"/>
    </method>
    <!-- The same switch pointed the other way: mute the PHONE's music stream, level untouched.
         BACKLOG #62 - whichever machine is the source of a forwarded stream should be silenceable
         from the surface that started the forwarding. Answers a JSON {ok, device, muted} rather than
         a bool, and "ok" only means the request reached a phone: Android can refuse a stream mute,
         and the refusal arrives later as phone_audio[device].error in MediaSessions. Which phone it
         addresses is MediaSessions' mute_target - the owner of the active session, falling back to
         whichever phone is connected. Not part of routing: audio-in taps the phone's playback
         capture, so muting the phone leaves what it is sending to this laptop playing. -->
    <method name="SetPhoneMute">
      <arg type="b" direction="in"/><arg type="s" direction="out"/>
    </method>
    <!-- This laptop's own players. One entry per browser TAB as well as per app, which is what makes
         per-tab volume possible: each carries its own id and its own volume. Note the units differ
         from the phone's: MPRIS reports microseconds and a 0.0-1.0 volume, the phone reports
         milliseconds and a volume *index* out of volume_max. lib/media.js normalises both.
         DeskMediaCommand takes no value argument - seeking has its own method with an int64. -->
    <method name="DeskMedia"><arg type="s" direction="out"/></method>
    <method name="DeskMediaCommand">
      <arg type="s" direction="in"/><arg type="s" direction="in"/>
      <arg type="s" direction="out"/>
    </method>
    <method name="DeskMediaSeek">
      <arg type="s" direction="in"/><arg type="x" direction="in"/>
      <arg type="s" direction="out"/>
    </method>
    <method name="DeskMediaVolume">
      <arg type="s" direction="in"/><arg type="d" direction="in"/>
      <arg type="s" direction="out"/>
    </method>
    <!-- The strip stack. Two traps in one document.
         1. The device numbers live nested under a per-backend object (wled.brightness, wled.on), not
            at the top level. Reading brightness off the root yields undefined and a slider at zero,
            which then jumps the strip the moment it is touched.
         2. wled.reachable does NOT mean the strip is there. It means realtime frames can be sent,
            which is true for any address that resolves - UDP is fire-and-forget. Use wled.answered,
            which is the only field that means the device replied. A status light built on reachable
            showed green from another city. -->
    <method name="LightStatus"><arg type="s" direction="out"/></method>
    <method name="DeskMediaMasterVolume">
      <arg type="d" direction="in"/><arg type="s" direction="out"/>
    </method>
    <!-- Find the phone. Both return a sentence describing what happened. -->
    <method name="RingPhone"><arg type="s" direction="out"/></method>
    <method name="StopRinging"><arg type="s" direction="out"/></method>
    <!-- One-time codes. OtpTake prints the code and *forgets it*, so it must only be called when
         something is going to use the result immediately - calling it to populate a label would
         consume the code and leave nothing to paste. -->
    <method name="OtpStatus"><arg type="s" direction="out"/></method>
    <method name="OtpTake"><arg type="s" direction="out"/></method>
    <!-- This laptop's sound, played on the phone. Cannot run at the same time as audio-in: together
         they are a feedback loop, which is why the status document names what it is exclusive with. -->
    <method name="AudioOutStatus"><arg type="s" direction="out"/></method>
    <method name="AudioOutStart"><arg type="s" direction="out"/></method>
    <method name="AudioOutStop"><arg type="b" direction="out"/></method>
    <!-- Lock this laptop when the phone leaves the room. Off by default, deliberately: a false
         positive locks a machine somebody is using. SetProximityLock takes a grace in seconds, and
         zero means keep whatever grace is already configured rather than lock instantly. -->
    <method name="ProximityStatus"><arg type="s" direction="out"/></method>
    <method name="SetProximityLock">
      <arg type="b" direction="in"/><arg type="u" direction="in"/>
      <arg type="s" direction="out"/>
    </method>
    <!-- Whether phone notifications are posted into GNOME's own tray. Distinct from the
         show-notifications setting in this extension, which only controls the grouped *list* in this
         menu: this one decides whether they become real desktop notifications at all. -->
    <method name="DesktopNotifications"><arg type="s" direction="out"/></method>
    <method name="SetDesktopNotifications">
      <arg type="b" direction="in"/><arg type="b" direction="out"/>
    </method>
    <!-- Virtual input: the phone driving this desktop's pointer and keyboard. OFF by default, and the
         one switch here that gives another device control of this machine, which is why it is worth a
         visible surface rather than a command only. InputEnable takes the mode as a second argument -
         'relative' is trackpad-only and cheaper, plain '' binds to the primary screen so absolute
         positioning and touch work. Pass '' when turning it off; the mode is ignored then. -->
    <!-- The laptop as the phone's audio device, over Bluetooth hands-free. Reports its own reason for
         every false: Bluetooth off here, nothing paired, phone out of range, or an audio card sitting
         in its 'off' profile - which reads as connected over BlueZ and carries no sound. This is the
         phone's own routing, so CALLS come through too; an app cannot do that, because Android
         forbids third-party call-audio capture. Deliberately not the route-switching control that was
         built and removed - see docs/BACKLOG.md 0b. -->
    <method name="BtAudio"><arg type="s" direction="out"/></method>
    <method name="BtAudioConnect">
      <arg type="b" direction="in"/><arg type="s" direction="out"/>
    </method>
    <method name="InputStatus"><arg type="s" direction="out"/></method>
    <method name="InputEnable">
      <arg type="b" direction="in"/><arg type="s" direction="in"/>
      <arg type="b" direction="out"/>
    </method>
    <!-- The phone's screen on this laptop. MirrorStatus describes the *offer* - whether we are
         announcing, how many sessions were granted or denied, and the guard's own state. It does NOT
         say whether a mirror is running right now, which cost a wrong guess once: there is no
         running field to read. The live answer is in Streams, as an entry whose kind is
         mirror-in. Same for every other stream, which is why this is the general method rather than
         a mirror-specific one. -->
    <method name="Streams"><arg type="s" direction="out"/></method>
    <method name="MirrorStatus"><arg type="s" direction="out"/></method>
    <method name="MirrorPhone"><arg type="b" direction="out"/></method>
    <method name="MirrorStop"><arg type="u" direction="out"/></method>
    <method name="RegisterShellBridge">
      <arg type="b" direction="in"/><arg type="b" direction="out"/>
    </method>
    <property name="Version" type="s" access="read"/>
    <property name="DeviceId" type="s" access="read"/>
    <property name="TlsFingerprint" type="s" access="read"/>
    <property name="VirtualCameraDevice" type="s" access="read"/>
  </interface>
</node>`;

const Proxy = Gio.DBusProxy.makeProxyWrapper(XML);

export class Daemon {
    constructor() {
        this._proxy = null;
        this._watchId = 0;
        this._onAvailability = null;
        this.available = false;
    }

    /**
     * Watch for the daemon coming and going rather than assuming it is up. It is a
     * plain systemd user unit, deliberately not D-Bus activated (§1.1), so it can be
     * stopped for a rebuild while the Shell keeps running.
     */
    connect_(onAvailability) {
        this._onAvailability = onAvailability;
        this._watchId = Gio.bus_watch_name(
            Gio.BusType.SESSION, NAME, Gio.BusNameWatcherFlags.NONE,
            () => this._appeared(),
            () => this._vanished());
    }

    _appeared() {
        try {
            this._proxy = new Proxy(Gio.DBus.session, NAME, PATH);
            this.available = true;
        } catch (e) {
            logError(e, 'Orbit: could not create daemon proxy');
            this.available = false;
        }
        this._onAvailability?.(this.available);
    }

    _vanished() {
        this._proxy = null;
        this.available = false;
        this._onAvailability?.(false);
    }

    destroy() {
        if (this._watchId) {
            Gio.bus_unwatch_name(this._watchId);
            this._watchId = 0;
        }
        this._proxy = null;
    }

    /** Call a method, never throwing into the Shell's main loop. */
    async call(method, ...args) {
        if (!this._proxy)
            return null;
        return new Promise(resolve => {
            try {
                this._proxy[`${method}Remote`](...args, (result, error) => {
                    if (error) {
                        // Expected while the daemon restarts; not worth a stack trace.
                        log(`Orbit: ${method} failed: ${error.message}`);
                        resolve(null);
                    } else {
                        resolve(result?.length === 1 ? result[0] : result);
                    }
                });
            } catch (e) {
                logError(e, `Orbit: ${method} threw`);
                resolve(null);
            }
        });
    }

    /**
     * Call a method that returns a JSON string, and parse it.
     *
     * Returns null for *every* failure — daemon absent, method absent, malformed JSON —
     * because the callers all treat null the same way: render a reason, not a blank. Note
     * that a method returning the empty string also lands here as null, which is right:
     * the daemon's convention is a real JSON document or nothing.
     */
    async callJson(method, ...args) {
        const s = await this.call(method, ...args);
        if (!s) return null;
        try {
            return JSON.parse(s);
        } catch (e) {
            log(`Orbit: ${method} returned unparseable JSON`);
            return null;
        }
    }

    get version() { return this._proxy?.Version ?? '—'; }
    get fingerprint() { return this._proxy?.TlsFingerprint ?? ''; }
    get deviceId() { return this._proxy?.DeviceId ?? ''; }
    get virtualCamera() { return this._proxy?.VirtualCameraDevice ?? ''; }
}
