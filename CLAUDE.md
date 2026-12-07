# Working on Orbit

## How to work here, unless told otherwise

This is the standing instruction, given 2026-08-26 and confirmed 2026-08-27:

> *"i want quick makign without spending too much token on parallelism… you make with confidence
> whatevr small task you can without testing them thoroughly, it can be done very well by taking
> reference from git rpeos. and already mastered versions. for maybe a bit complex task, you may run
> tests… but yes, please start releasing more and more features so taht we finish it in time. wherver
> you feel stuck please ask me."*

In practice:

* **Ship, do not deliberate.** Small tasks go in with confidence and without exhaustive verification.
  Batch them — several Android fixes in one APK build, several extension fixes in one install, because
  the build and the logout are the expensive parts, not the edits.
* **Test where the cost of being wrong is high**, or where a bug is invisible in the code and obvious on
  the device. `daemon/` has 359 tests and they are cheap; `android/app/src/test/` exists for pure
  functions and was added exactly because a slider bug read fine and behaved terribly.
* **One or two background agents at most.** Six in parallel exhausted the session limit once.
* **Do not wait for the user between tasks.** Continue to the next item and report in batches.
* **Ask when genuinely stuck**, or when a decision is theirs — especially UI taste. They will say what
  they want changed, and that iteration is expected rather than a failure.

## Read the thing you are replacing

Also standing, and it has paid off repeatedly:

> *"you gotta really really refer to those technologies that you are replacing. and the plus poitn it
> they are open source and you can actually look into their codebase using git."*

Shallow clones live in `~/orbit-references/`: `hyperhdr`, `mutter`, `wled`, `gsconnect`. Things this has
settled that reasoning had got wrong: HyperHDR's real spring-damper interpolator and its colour pipeline;
that a resume must wait ~3 s before touching the network; that the screen *lock* — not sleep — is what
kills a PipeWire capture; that Mutter's `Session creation inhibited` has exactly one source. GNOME's own
JS is readable too (`strings` on `/usr/lib64/gnome-shell/libshell-*.so`), which is how the
`setToggleState`-re-emits-`toggled` trap was found before it shipped.

## Ground rules that have bitten

* **Never fire two ESP relays in the same millisecond.** The firmware calls it a real inrush and brownout
  risk on a shared supply. The daemon enforces the stagger; do not add a second one in a UI on top.
* **Absolute, not toggle.** Use `relay-on`/`relay-off`, never the bare `relay` kind, anywhere a UI draws
  a known state.
* **An automatic action must not write to the store that records what the user asked for.** Doing that in
  the sleep handler disabled the very supervisor that would have recovered.
* **Changed GNOME extension JS needs a logout.** Disable/enable does not re-import it — re-verified on
  Shell 50.4. Bump `BUILD_STAMP` on every install so the journal proves which build is running, and run
  `extension/check.sh` before installing.
* **`docs/password.txt`** is a credential file, not documentation. Leave it alone.

## Where the state is written down

`docs/STATUS.md` (what works, verified on real hardware), `docs/BACKLOG.md` (everything outstanding,
ordered by effort), `docs/GOTCHAS.md` (traps, each one paid for), `docs/CHANGELOG.md` (what changed and
why, including the mistakes). Update them as part of the work, not afterwards.
