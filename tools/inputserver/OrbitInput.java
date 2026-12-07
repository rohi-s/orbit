package dev.orbit.inputserver;

import android.hardware.input.InputManager;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyEvent;
import android.view.MotionEvent;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.reflect.Method;

/**
 * A resident input injector for Orbit, run on the phone as the `shell` user.
 *
 * ## Why this exists
 *
 * Orbit drove the phone by shelling out to `adb shell input tap X Y`. Measured on this device that costs
 * **171 ms per event**: roughly 95 ms to set up an adb connection and 76 ms for the JVM that
 * `/system/bin/input` starts *for every single event*. The result feels exactly as laggy as it sounds, and
 * it is the difference between a remote you can type on and one you fight.
 *
 * There is no cheaper route from outside. `sendevent` would bypass the framework entirely, but SELinux
 * denies the shell domain write access to `/dev/input/*` — confirmed on this device, where `shell` is even
 * in the `input` group and the node is still not writable.
 *
 * So the JVM has to stop being per-event. This process is started once through `app_process`, keeps one
 * JVM alive, and reads events from stdin. Injection itself then costs a binder call.
 *
 * ## Why reflection
 *
 * `InputManager.injectInputEvent` is hidden, not private — it exists on the platform and is callable by a
 * process holding `INJECT_EVENTS`, which the `shell` user does. It is absent from `android.jar`, so it
 * cannot be called directly and reflection is the only option rather than a preference.
 *
 * `InputManager.getInstance()` is used where present. It was removed in later platform versions in favour
 * of `InputManagerGlobal`, so both are tried — the failure mode of guessing wrong is a process that starts
 * and silently injects nothing.
 *
 * ## The protocol is line-based on purpose
 *
 * One command per line, whitespace separated. A binary protocol would save a few microseconds against a
 * cost dominated by a binder round trip, and would make this impossible to debug by hand — being able to
 * type `tap 360 800` into it while diagnosing is worth more than the saving.
 *
 * `up` deliberately takes no coordinates: a pointer-up carries the last position, and requiring it again
 * invites the caller to send a stale one.
 */
public final class OrbitInput {

    /** `INJECT_INPUT_EVENT_MODE_ASYNC`. Fire and forget: waiting for the app to finish handling an event
     *  would serialise the whole stream behind the slowest frame, which is what a dropped-frames stutter
     *  during a drag actually is. */
    private static final int MODE_ASYNC = 0;

    private static Object inputManager;
    private static Method injector;

    /** Where the current gesture started, so a move or an up can carry a correct downTime. */
    private static long downTime = 0;
    private static float lastX = 0, lastY = 0;

    public static void main(String[] args) {
        try {
            bind();
        } catch (Throwable t) {
            // Printed to stderr and fatal: a server that cannot inject is worse than no server, because
            // the caller would think control was working.
            System.err.println("orbit-input: cannot reach InputManager: " + t);
            System.exit(2);
        }
        System.out.println("orbit-input ready");
        System.out.flush();

        try (BufferedReader in = new BufferedReader(new InputStreamReader(System.in))) {
            String line;
            while ((line = in.readLine()) != null) {
                try {
                    handle(line.trim());
                } catch (Throwable t) {
                    // One bad line must not end the session. The caller may be mid-gesture, and exiting
                    // would leave a finger held down on the screen with nothing able to lift it.
                    System.err.println("orbit-input: " + line + " -> " + t);
                }
            }
        } catch (Throwable t) {
            System.err.println("orbit-input: stdin ended: " + t);
        }
        // EOF means the laptop is gone. Exiting keeps a dead session from lingering as a stray
        // app_process, which is the kind of leak that is only noticed weeks later.
        System.exit(0);
    }

    private static void bind() throws Exception {
        Class<?> im = Class.forName("android.hardware.input.InputManager");
        try {
            Method get = im.getMethod("getInstance");
            inputManager = get.invoke(null);
        } catch (NoSuchMethodException e) {
            // Newer platforms moved the singleton. Tried second because this device is API 33, where
            // getInstance still exists — ordering it this way means the common path does not depend on a
            // class that may be absent.
            Class<?> global = Class.forName("android.hardware.input.InputManagerGlobal");
            inputManager = global.getMethod("getInstance").invoke(null);
            im = global;
        }
        injector = im.getMethod("injectInputEvent", InputEvent.class, int.class);
    }

    private static void inject(InputEvent e) throws Exception {
        injector.invoke(inputManager, e, MODE_ASYNC);
    }

    private static void handle(String line) throws Exception {
        if (line.isEmpty()) return;
        String[] p = line.split("\\s+", 2);
        String cmd = p[0];
        String rest = p.length > 1 ? p[1] : "";

        switch (cmd) {
            case "tap": {
                String[] a = rest.split("\\s+");
                float x = Float.parseFloat(a[0]), y = Float.parseFloat(a[1]);
                long t = SystemClock.uptimeMillis();
                motion(MotionEvent.ACTION_DOWN, x, y, t, t);
                motion(MotionEvent.ACTION_UP, x, y, t, SystemClock.uptimeMillis());
                break;
            }
            case "down": {
                String[] a = rest.split("\\s+");
                lastX = Float.parseFloat(a[0]);
                lastY = Float.parseFloat(a[1]);
                downTime = SystemClock.uptimeMillis();
                motion(MotionEvent.ACTION_DOWN, lastX, lastY, downTime, downTime);
                break;
            }
            case "move": {
                String[] a = rest.split("\\s+");
                lastX = Float.parseFloat(a[0]);
                lastY = Float.parseFloat(a[1]);
                motion(MotionEvent.ACTION_MOVE, lastX, lastY, downTime, SystemClock.uptimeMillis());
                break;
            }
            case "up": {
                motion(MotionEvent.ACTION_UP, lastX, lastY, downTime, SystemClock.uptimeMillis());
                break;
            }
            case "swipe": {
                String[] a = rest.split("\\s+");
                float x1 = Float.parseFloat(a[0]), y1 = Float.parseFloat(a[1]);
                float x2 = Float.parseFloat(a[2]), y2 = Float.parseFloat(a[3]);
                int ms = a.length > 4 ? Integer.parseInt(a[4]) : 250;
                swipe(x1, y1, x2, y2, ms);
                break;
            }
            case "key": {
                int code = Integer.parseInt(rest.trim());
                long t = SystemClock.uptimeMillis();
                key(KeyEvent.ACTION_DOWN, code, t, t);
                key(KeyEvent.ACTION_UP, code, t, SystemClock.uptimeMillis());
                break;
            }
            case "text": {
                // One KeyEvent per character via the character map, which is what `input text` does. Not
                // every character is representable — anything the map cannot produce is skipped rather
                // than silently mangled into a different key.
                KeyEvent[] events = android.view.KeyCharacterMap
                        .load(android.view.KeyCharacterMap.VIRTUAL_KEYBOARD)
                        .getEvents(rest.toCharArray());
                if (events != null) {
                    for (KeyEvent e : events) {
                        inject(withSource(e, InputDevice.SOURCE_KEYBOARD));
                    }
                }
                break;
            }
            case "ping":
                System.out.println("pong");
                System.out.flush();
                break;
            case "quit":
                System.exit(0);
                break;
            default:
                System.err.println("orbit-input: unknown command " + cmd);
        }
    }

    private static void swipe(float x1, float y1, float x2, float y2, int ms) throws Exception {
        long start = SystemClock.uptimeMillis();
        motion(MotionEvent.ACTION_DOWN, x1, y1, start, start);
        // ~120 Hz of intermediate points. Enough that a fling is recognised as one, and cheap now that a
        // move costs a binder call instead of a JVM start.
        int steps = Math.max(2, ms / 8);
        for (int i = 1; i < steps; i++) {
            float f = (float) i / steps;
            long at = start + (long) (ms * f);
            // Sleep to the intended time rather than a fixed delay, so the gesture's *velocity* is right —
            // a swipe delivered too fast is read as a fling and scrolls much further than asked.
            long now = SystemClock.uptimeMillis();
            if (at > now) Thread.sleep(at - now);
            motion(MotionEvent.ACTION_MOVE, x1 + (x2 - x1) * f, y1 + (y2 - y1) * f, start, at);
        }
        long end = start + ms;
        long now = SystemClock.uptimeMillis();
        if (end > now) Thread.sleep(end - now);
        motion(MotionEvent.ACTION_UP, x2, y2, start, end);
    }

    private static void motion(int action, float x, float y, long down, long when) throws Exception {
        MotionEvent e = MotionEvent.obtain(down, when, action, x, y, 0);
        e.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        inject(e);
        e.recycle();
    }

    private static void key(int action, int code, long down, long when) throws Exception {
        KeyEvent e = new KeyEvent(down, when, action, code, 0);
        inject(withSource(e, InputDevice.SOURCE_KEYBOARD));
    }

    private static KeyEvent withSource(KeyEvent e, int source) throws Exception {
        // `setSource` is hidden on KeyEvent, and an event with source UNKNOWN is dropped by the input
        // dispatcher without complaint — the single most confusing way for this to "work" and do nothing.
        Method m = KeyEvent.class.getMethod("setSource", int.class);
        m.invoke(e, source);
        return e;
    }
}
