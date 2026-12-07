# ORBIT — WHAT WORKS, WHAT DOESN'T

Plain-language status. Updated 18 August 2026.

Technical detail, verification evidence and the list of things that have already wasted a
debugging session live in **`docs/GOTCHAS.md`** — read that before touching an area, not this.

---

## Working today

Everything in this section has been tested against the real phone and the real laptop, not just
against a stub. Where something is only half-true, it says so.

### Connection

| Feature | Notes |
|---|---|
| Phone and laptop pair over an encrypted link | Certificate is pinned on first pairing, so a later impostor is rejected rather than trusted |
| Reconnects on its own, in about 3 seconds | The phone remembers the laptop's address; it no longer waits to overhear a broadcast |
| Laptop announces itself every minute | So a phone that was killed and restarted can always find its way back |
| Works over Wi-Fi and over USB cable | It measures both and picks; USB is roughly 12× faster |
| Survives the phone's app being killed | Which Android does constantly — that is treated as normal, not an error |

### Everyday features

| Feature | Works? | Notes |
|---|---|---|
| Phone battery in the top bar | Yes | Drawn as a real arc. Shows nothing rather than 0% when there is no reading |
| Copy on laptop → paste on phone | Yes | |
| Copy on phone → paste on laptop | **Partly** | Only while the Orbit app is open. Android 10+ forbids background clipboard reading — this is a platform rule, not a missing feature. Sharing text to Orbit works from anywhere |
| Clipboard history on the laptop | Yes | With pinning. Passwords, one-time codes and API keys are deliberately **not** saved to history |
| Send files, either direction | Yes | Tested at 2–3 MB both ways, byte-for-byte identical. Resumes if interrupted. Share any file to Orbit from the phone |
| Phone notifications on the laptop | Yes | **Real Linux notifications** — posted into GNOME's own notification service, so they pop up live, sit in the tray, respect Do Not Disturb and show the phone app's own name and icon. The phone's buttons (Answer, Decline, Mark read…) appear on the bubble |
| Dismissing works both ways | Yes | Clear it on the phone and the laptop bubble goes; dismiss the bubble and it clears on the phone |
| Typing a reply from the bubble | **No — not possible** | GNOME does not support typed replies in notifications (KDE does). The bubble shows "Reply in Orbit" and the text box lives in Orbit's menu instead |
| Notifications sorted by importance | Yes | Calls first, then messages, marketing last. **Nothing is ever hidden** — low-priority items sort to the bottom and look dimmer, but stay reachable |
| See and control what's playing on the phone | Yes | Play, pause, skip, seek, volume. The progress bar moves without either side sending anything |
| One-time codes from texts | Yes | An OTP arriving on the phone is picked out of the notification and held for five minutes. `orbitctl otp take` gives it to you once and forgets it. Decoys like "order 4821 has shipped" and "12345 steps today" are correctly ignored |
| Voice commands | Yes | Say it, the laptop does it — profiles, light colour, fan, dimmer, play/pause/next, battery, lock. ~1.5–2s per command. The wake word needs the Orbit Node, so for now you start it with `orbitctl voice listen` |
| Honest performance figures per feature | Yes | Real measured bytes, memory and CPU. Anything not measured shows as blank, never as a guess |

### Screen and camera

| Feature | Works? | Notes |
|---|---|---|
| Phone as a webcam | Yes | Appears as a normal camera to any app — browsers, Zoom, anything |
| Phone screen on the laptop | Yes | In a window. Hardware-encoded on the phone, hardware-decoded on the laptop |
| Laptop screen on the phone | Yes | Sent at full 1920×1080 |
| Phone as a second monitor | Yes | A genuinely new display the desktop treats as real — you can drag windows onto it |
| Control the laptop from the phone | Yes | Keyboard, mouse, scrolling, touch. **Off by default** and must be switched on each time, because this is remote control rather than a data feature |

### Home and automation

| Feature | Works? | Notes |
|---|---|---|
| Lights follow the laptop's audio | **Yes — on the real strip** | `orbitctl ambient on`. Bass red, mid green, treble blue. Takes audio from the output monitor, so headphones do not stop it |
| Ambient lighting through HyperHDR | **Yes — driving the real 99-LED strip** | Colours, effects, notification flashes. Verified against the actual WLED ESP32-C3 at 192.168.1.30: Orbit overrides the screen grabber at priority 100 and releases it cleanly |
| Fan speed, dimmer, AC buttons, wake-on-LAN | **Yes — tested on the real ESP8266** | Confirmed by the device's own log: Wake-on-LAN and `Fan speed 1` / `Fan speed 0` all appear in `/api/status`. AC buttons not exercised, because that fires infrared at a real air conditioner |
| Turn a light on or off (not just toggle) | **Yes — idempotent, on real hardware** | `orbitctl`/API `on=true` twice in a row moves the relay once. It compares against the optocouplers on the device, so it also self-corrects after someone uses the wall switch |
| See what the lights are actually doing | **Yes** | `/api/state` reports `relays` as *measured* from the optocouplers. Fan is reported as *intended* — there is no fan feedback — and dim is not reported at all, because in your firmware dim is an action rather than a state |
| Relay switching with a 1.5 s safety gap | **Enforced; relays not toggled on purpose** | Never fires two relays at once — your firmware warns about a real brownout risk from that. Deliberately never tested by hammering real relays, for the same reason |
| Room profiles driving lights **and** the fan together | **Yes — on real hardware** | The Phase 4 goal. One command set warm light on the strip and the fan to speed 1; the ESP logged the fan change itself |
| Room profiles (work, movie, away, guest, presentation) | Yes | Plain text file you can edit: `~/.config/orbit/profiles.json` |
| Lock the laptop when the phone leaves | Yes | **Off by default**, 90-second grace period, and it respects Caffeine when you have told the machine to stay awake |
| Automation API for scripts | Yes | Local web API on port 1799 plus D-Bus. Needs a token — see the note under "Decisions worth knowing" |
| `orbitctl` command line | Yes | Everything above is drivable from the terminal |

---

## Needs you

| # | What | Why it needs a person |
|---|---|---|
| U1 | Turn the laptop into a Wi-Fi hotspot at home, and join the phone to it | Only worth doing at home while on ethernet. Android blocks joining a network from a script, so the phone side is a manual tap. Run `tools/laptop-ap.sh up`. **Optional** — everything works without it, just slower over your congested 2.4 GHz |
| ~~U2~~ | ~~Add `/api/state`~~ — **done**: NodeMCU v1.5 flashed over OTA, Arduino v1.5 flashed by you, one wire added | This is your call, not a task I can do. It is **firmware only, no rewiring** — the optocouplers already read the true line state. Doing it turns "flip the light" into "turn the light on", makes room profiles safe to run twice, and means a switch flipped by hand is noticed. The laptop side is already written and tested; it starts working the moment the endpoint answers |
| U3 | Flash the ESP32-C3 when you want the Orbit Node | Physical hardware. Nothing else is blocked by it |

Screen mirroring consent will ask every single time you start it. That is Android's rule and
cannot be remembered — and should not be, since it is the only thing stopping an app from
recording your screen quietly.

---

## Recently fixed

- **The phone now recovers on its own after a network change.** It used to sit with the link down for
  minutes after moving between networks, and only a force-stop fixed it. The cause was not the retry
  path — that was fine. It was one line: the service slept `delay(HEARTBEAT_MS)`, a **five-minute
  blind wait**, while holding what it believed was a live connection. Nothing looked at the socket
  during that window, so a link that died one second in stayed dead for the remaining 299.

  The first suspect was wrong, and it is worth recording why: the daemon had recently started sending
  a slimmer announcement, so a parsing failure looked likely. Poisoning the phone's remembered
  address to an unreachable one disproved it — the announcement fallback recovered on its own in
  about 30 seconds, so parsing was never broken.

  Two changes: the sleep is now taken in three-second slices that check whether the link is alive,
  and Android's `ConnectivityManager` tells us directly when the network changes, which costs nothing
  since the permission was already declared. **Measured: about 4 seconds**, over a real Wi-Fi
  off/on, with the phone's log showing `network lost; the link is presumed dead` followed by
  `peer identity: rohi-s`. Down from up to five minutes.

- **A finished scan now says so.** Scans landed in `~/Downloads/Orbit/` in complete silence, which is
  indistinguishable from nothing having happened — this is why a scan appeared to vanish. Received
  files and completed scans now raise a real desktop notification. The scan one states whether the
  page was actually cropped, since an uncropped photo saved under a scan's name is the failure worth
  knowing about and cannot be seen from the filename.

- **Scanned PDFs are searchable.** The text was being recognised and then thrown away: the PDF was
  built separately from the image, so `pdftotext` on a scan returned nothing. Tesseract now writes
  the PDF in the same pass, embedding the text over the page. The page is also sized to A4 height
  instead of a fixed 200 DPI, which previously made the same document come out 4.6 inches wide from a
  small photo and over 12 inches from a phone camera.

  Side note on how good this is: the raw skewed photo of a page yields **nothing** from tesseract
  directly, while the same photo through the scanner yields all four lines verbatim. The deskew and
  clean-up are doing the real work, not the crop.

- **Ambient lighting now shows the stereo image.** The left and right halves of the strip follow the
  left and right audio channels. HyperHDR's `color` command can only set the whole strip, so this goes
  through its `image` interface — the strip is a full perimeter of 99 LEDs, 49 left of centre and 50
  right, and HyperHDR maps each LED's configured area onto the image it is handed.

  Verified by reading the LED values back off the running strip rather than trusting the send: an
  80 Hz tone panned hard left and a 6 kHz tone panned hard right produced `left [224,2,0]` and
  `right [0,0,224]` — pure red one side, pure blue the other.

  Three things had to be fixed on the way, all found by measuring:

  - **Bands were being compared by their average, which made treble structurally invisible.** The
    three bands hold 11, 82 and 650 FFT bins, so averaging divides a tone's energy by the width of
    its band: the same 6 kHz tone read 0.9 as a band average and 52.5 as a band peak, a 58x
    under-reading. That is why the lights came out red almost regardless of what was playing. Bands
    are now compared by the mean of their loudest few bins, which does not care how wide they are.
  - **The lights froze instead of fading when music stopped.** `parec` delivers *nothing* while the
    sink is idle rather than delivering silence — measured at 73 chunks covering 3.4s of audio across
    5.4s of wall time, with a maximum gap of 2002 ms. A loop driven purely by arriving audio
    therefore stops updating the moment playback stops. Reads now have a timeout, and a timeout
    counts as silence, so the documented fade actually happens.
  - **Silence used to mean a black strip**, which overrode the screen grabber and switched the bias
    lighting off — worse than doing nothing. After 1.5s of quiet Orbit now drops its priority and
    hands the strip back to the grabber, and picks it up again when something plays. Measured over a
    full cycle: grabber → music → Orbit → silence → grabber, with the handback about 5s after the
    music ends and pickup 2-3s after it restarts.

  One shared gain runs across both channels on purpose. Per-channel gain would normalise each side to
  its own peak, so a hard-panned mix would come out as two equally bright halves and the stereo image
  would vanish.

- **Clipboard images work in both directions.** Copy an image on the laptop, run `orbitctl copy-image`,
  and it is on the phone's clipboard; an image sent from the phone lands on the laptop's clipboard with
  a notification saying to press Ctrl+V. Verified byte-for-byte rather than by eye: 9339 bytes
  laptop-side and 6634 bytes on the real phone, both sha256-identical to the source, with the image
  readable back off the actual Wayland clipboard and out of `Download/Orbit/` on the phone.

  Built on the existing file-transfer machinery through a new `purpose: "clipboard"` rather than a
  second chunking path, so resume, hash verification and the stall sweep come along for free. History
  shows images with their real dimensions — `[image 800x450 jpeg, 27 KB]` — read by a small PNG/JPEG
  header parser rather than a new image dependency.

  Two deliberate asymmetries. Images are sent **on request**, not automatically: text is small enough
  to sync continuously, a screenshot is megabytes and should not quietly spend the phone's data. And
  automatic phone-to-laptop clipboard *image* sync is not possible at all — since Android 10 an app
  cannot read the clipboard without focus — so sharing to Orbit is the path in that direction. That is
  a platform rule, not a gap to be closed later.

- **Multi-page documents, correctable before they become a PDF.** The single-shot scanner had the
  wrong shape: a real document is several pages, its detected edges are a guess that is sometimes
  wrong, and a page photographed in a hurry is sideways. Finalising each photo the moment it landed
  made every one of those unfixable.

  Pages now collect in a **draft**. Each is auto-detected on arrival and nothing is committed until you
  say so, and everything is editable in between:

  ```
  orbitctl doc list
  orbitctl doc show <id>
  orbitctl doc set <id> <page> --corners 'x,y x,y x,y x,y' | --auto | --full
  orbitctl doc set <id> <page> --rotate 270 --mode mono
  orbitctl doc order <id> 3,1,2,4
  orbitctl doc remove <id> <page>
  orbitctl doc finish <id> "Desk notes"        # one PDF; add --ocr if you want a text layer
  ```

  Verified on four real photos: all four arrived into one draft, a hand-set crop, a rotation, a colour
  change and a reorder all applied, and `finish` produced a single 4-page A4 PDF. Corners are given in
  the original photo's pixels and stored against the original, so editing is non-destructive — every
  re-render starts from the full-resolution photo rather than compounding the last crop.

  **OCR is off by default**, on request. It is rarely wanted, it costs a tesseract run and an upscale
  per page, and it cannot be trusted on handwriting — measured mean per-word confidence **37** on a page
  of notes against **96** on print. Even when asked for, a text layer below a confidence floor is left
  out rather than embedded, because a PDF that is "searchable" for `"Poo fr29-e Lo SMe"` is worse than
  one with no text layer at all: the search finds nothing and the noise contaminates copy-paste.

  Colour mode now white-balances to the paper rather than reproducing the room's lighting. A test page
  that came out visibly green measures a near-neutral `[238,244,238]` paper white afterwards.

  Two bugs found while building it, both worth knowing: phone photos carry an EXIF orientation tag, and
  reading one without applying it gives a rotated image in which the corner detector happily finds a
  perfectly good *landscape* page; and four pages arriving at once each did read-modify-write on the
  draft index, so four transfers completed and the draft held **one** page. The draft is now locked
  with `flock` for a whole read-modify-write cycle, because the daemon is not the only writer —
  `orbitctl doc set` is a separate process that may run while a page is landing.

  **The phone now captures multi-page too.** Scanning is a session: one document id, a page sent the
  moment it is taken rather than all of them at the end, and a prompt after each one — *add page*,
  *finish and save the PDF*, or *stop and edit on the laptop*. Sending as you go means the upload of
  page one overlaps photographing page two, and a session interrupted half way has still delivered the
  pages already taken. The id is generated on the phone, so capturing works with the laptop asleep;
  pages queue and land later.

  Verified: two pages collected into one draft, then a `doc_finish` from the peer produced a 2-page A4
  PDF and a "Document ready" notification. The camera loop itself needs a physical tap, so that part is
  yours to confirm.

  Corner editing is still a CLI, deliberately: the visual editor is a front end onto exactly these
  operations, which is why they were built and tested first.

- **The phone recovers from its own service being killed.** This was the real reason scans vanished, and
  it is the worst failure shape yet: the app's process was alive for over an hour, the notification
  listener was working, and `OrbitService` — which owns the link — was simply **not running**. No
  session, no error, and nothing on the phone to look at, because a service that is not running posts no
  notification. `START_STICKY` does not cover it; that is for the process dying, not the service being
  stopped underneath a living process.

  The notification listener is now the watchdog, because it is the thing that survives — the system
  binds it and rebinds it after a kill, which is exactly why it was still alive to notice. Measured:
  force-stopping the entire app, the link was back **~5 s later with no user action at all**.

  The original cause is still unknown (logcat had rotated) and Samsung battery management is only a
  guess, so the restart count and downtime are recorded rather than assumed. The app is also now exempt
  from doze.

- **Reconnecting after a network change is fast.** The daemon announced every 60 s regardless of whether
  anyone was connected, so a phone that had just changed network was stranded for up to a minute — a
  real move measured ~46 s, then connected 3 s after a manual announce. The cadence now follows the
  state: 5 s while nothing is connected, 60 s once something is. Same move, now ~3 s.

- **Notifications are no longer re-announced on every reconnect.** The phone resends its whole shade
  when the link returns, which is right; the mistake was on the laptop, where the record of what had
  already been shown lived only in memory. After a daemon restart every notification was posted as new —
  and since they never expire, they were still in the tray, so the whole history came back at once.
  Verified A/B across a restart: **0** notifications posted with the record present, **10** with it
  deleted.

- **The daemon no longer holds dead connections.** It had the same half-open blindness as the phone:
  a session logged open at 11:08 was not closed until 12:27 — 78 minutes of everything sent to that
  phone going into a socket nobody would read — and reconnects leaked sockets, three at once. Sessions
  now track when something was last *received*, probe a quiet peer, and are torn down after 45s of
  silence; a new connection closes the one it replaces; and the TLS handshake and identity read each
  have a 15s deadline, verified by connecting and staying silent (dropped at exactly 15.0s).

- **USB tethering is preferred automatically.** Advertised addresses were in whatever order
  `ip addr` printed, so the phone sat on Wi-Fi at 3.25ms while the tether at 0.73ms went unused. They
  are now ordered by path quality, tethering first.

- **SMS works.** `orbitctl sms` lists conversations, `sms read <id|name>` opens one, `sms send` replies.
  Nothing is fetched until asked — conversation list on request, bodies per thread — so idle cost is
  zero. An ambiguous name is refused with the candidates named rather than guessed at. Verified on 50
  real conversations. *Sending is untested* (costs a real message) and message bodies are never written
  to the log.

- **Find my device works, both directions.** `orbitctl ring` rings the phone over silent mode via the
  alarm stream; the phone can ring the laptop. Both have a Stop button on the device being found, which
  is the point — the far device may be the one you cannot reach. Both raise volume and put it back
  exactly, including when the ring times out unattended. Laptop direction verified end to end; the phone
  direction is built but **untested, waiting for a home test** since it is deliberately loud.

- **WhatsApp notifications show the right message, and the chat's own picture.** Two bugs, found by
  dumping real notification extras rather than guessing. WhatsApp posts a *group summary*
  (`InboxStyle`, "5 messages from 4 chats", all of them in `textLines`) alongside one `MessagingStyle`
  notification per chat; Orbit forwarded both, so every new message re-posted the accumulated list whose
  first line is an older message. Summaries are now dropped, as Android itself drops them — including on
  the resync path, which is the one that runs on every reconnect (`1 group summaries skipped`). Body text
  now comes from the *last* entry of `android.messages`, with the sender prefixed in group chats.
  The avatar comes from the notification's `Person` icon (WhatsApp leaves `EXTRA_LARGE_ICON` null), cached
  per conversation instead of per package — the old key meant the first chat to arrive supplied the icon
  for every chat in that app. *Avatar rendering is still unverified against a live message.*

- **SMS sending verified for real**, including to a contact with no existing thread: the phone looks the
  name up in its address book, and the message is filed in the phone's own SMS database so it appears in
  the Messages app and in the thread list. Ambiguous names are refused with candidates named.

- **Photo streaming works.** A new photo or screenshot announces itself with a thumbnail and a desktop
  notification; the original transfers only when asked (`orbitctl photos get <id>`), or automatically if
  you turn that on — off by default, because a camera shot is 3-5 MB. Verified: fetched original is
  **md5-identical** to the phone's copy and lands in `~/Pictures/Orbit`, not Downloads.

  Two real defects found and fixed while testing. MediaStore on API 30+ rejects `LIMIT` in a sort order
  (`Invalid token LIMIT`) even though the SMS provider accepts it, so the query uses a Bundle. And the
  observer fires *before* the file is written, so the first screenshot announced itself as "0 KB" — the
  scan is now debounced 900 ms, which also coalesces the several events one photo produces, with a
  file-descriptor fallback for the size.

- **Run laptop commands from the phone.** Commands live in `~/.config/orbit/commands.json`; the phone is
  sent only `{id, name, description, confirm}` and can ask for one **by id**. It can never send a command
  line — that is the whole security design, since the pinned certificate protects the transport, not the
  phone. Verified: `ping-laptop` ran with exit 0 from a phone-initiated request, and `rm-everything` was
  refused with `no command with id`. argv commands are executed directly, not shelled, so a `;` in an
  argument cannot run a second command (there is a test for exactly that). On the phone the commands
  appear as buttons on a notification — reachable in one gesture, and Android caps it at three actions.

  The loader also reports a command whose program is not on PATH, because the first draft shipped
  `playerctl` examples that are not installed here and every button silently failed.

- **Control the phone from the laptop.** `orbitctl phone tap X Y | swipe … | key <name> | type <text> |
  wake`. Verified against the real phone: `key home` put the launcher in the foreground, swipe/tap/type
  all execute.

  It goes through **ADB**, not the companion app, and that is not a shortcut — injecting input needs
  `INJECT_EVENTS`, a signature-level permission no third-party app can hold. scrcpy does the same thing
  for the same reason: it pushes a server and runs it as the `shell` user. Cost: **~86 ms per event**,
  because each one starts a JVM on the phone. Good for taps, keys and typing; not for smooth dragging —
  that would need scrcpy's long-lived server, which is a much bigger piece of work.

  Text is escaped before it reaches the device shell: spaces become `%s` (without which `input text hello
  world` types only "hello") and shell metacharacters are escaped, with tests for both.

- **Rich clipboard: dropped on the laptop side, kept everywhere else.** HTML flows over the protocol both
  ways, is stored in history, and Android sets and reads it natively — it has no restriction. What does
  not work is *pasting* rich content into laptop apps: GNOME only lets a focused client own the selection,
  and a background GTK helper reports `set_content: true, is_local: true, mapped: true` while the
  compositor quietly keeps the previous owner. Polled for 7 s: the clipboard never changed.

  The Shell extension could do it, since the Shell is privileged — but `St.Clipboard` sets one mimetype at
  a time, so it needs a custom `Meta.SelectionSource` subclass, `Meta` is not inspectable outside the
  Shell, and every iteration costs a logout. Not worth it. The write is **verified by reading the
  clipboard back** and falls back to plain text, so the behaviour is never worse than before.

- **Sticky notes, shared both ways.** `orbitctl notes add/edit/rm/pin`. On the phone each note is a
  notification with a reply field, so a note can be written or edited from the shade with no new screen —
  which is also what a sticky note *is*: something that sits there until dealt with.

  The design point that matters is deletion. Notes are exchanged as a full set on every connect, so a
  plain delete would be undone by the next sync. Deletes therefore leave a tombstone, kept 30 days.
  Verified end to end: a note deleted here, then re-offered by a peer that never heard about the delete,
  stayed deleted (`notes synced changed=0`). There are also tests that merging is idempotent, so two
  devices cannot ping-pong updates forever.

- **Send links between devices.** `orbitctl link send <url>`; a link from the phone opens here. Only
  `http` and `https` are accepted — an allow-list, because a block-list of dangerous schemes is one you
  are always an entry behind. Verified: `file:///etc/passwd` refused with the reason and recorded as not
  opened, `https://example.com/` opened. Control characters and 4 KB+ URLs are refused too.

- **Control the laptop's own media from the phone.** `deskmedia` controls everything with an MPRIS
  player — Firefox, VLC, Spotify — with nothing installed: play, pause, skip, seek, per-player volume.
  Verified against live Firefox: read the track and position, seeked to 1:01 of 4:11, toggled and
  restored the original state.

  **Correction, 2026-08-22: this did not replace the browser extension, and the extension is now built.**
  MPRIS is the base and stays — it is the only source for VLC and anything else without a browser — but it
  cannot express a *tab*. MPRIS publishes one instance per browser process, so three tabs playing is one
  controller, and its `Volume` is per process (measured: 1.0 while the tab was actually at 0.3). Firefox's
  metadata is also starved on some sites, YouTube among them. `browser/` fixes both; `merge_browser_tabs`
  supersedes only the reporting browser's own MPRIS entry and falls back to it after 90s of silence.

  The extension would have been the *narrower* result by the *more fragile* route: release Firefox 153
  refuses unsigned extensions permanently, so it would need signing or a temporary load that vanishes on
  restart. Position is sent as a `(position_us, position_at)` pair so a progress bar extrapolates instead
  of polling, the same rule the phone's media plugin uses.

- **The document scanner's real bug is fixed.** `ScanActivity` was declared `android:noHistory="true"`,
  which finishes an activity as soon as it is not visible — and Android never delivers `onActivityResult`
  to such an activity. The camera is fullscreen, so the activity died the moment the viewfinder appeared.
  The photo was written (that happens before the camera launches) and nothing ever forwarded it. **Every
  scan taken this way was lost**, which is why nothing arrived all day, and why the multi-page and EXIF
  work made no difference: it was all downstream of a flow that could never deliver. Needs a real scan on
  the phone to confirm end to end.

- **Three independent code reviews, and what they found.** Fixed so far: a UTF-8 byte-slice panic in the
  command runner reachable from any output over 4 KiB containing a multi-byte character (it killed the
  session); a timeout that killed nothing because `wait_with_output` had consumed the child; a Stop button
  that silenced the notification and the volume but not the sound; a session map `get`-then-`remove` with
  an await between them, which let a superseded session delete its replacement and leave a live socket
  with no session; an unbounded `send` that made a wedged session unkillable and blocked every broadcast
  behind it; a newline in `phone type` that ran a second command as the shell user; notes state held only
  in memory while its notifications outlived the process; and a transfer that lost the link mid-send,
  deleted its own queue entry and logged success.

  **Still outstanding**, worst first: transfer resume is keyed on filename only, so a leftover `.part`
  from a different file with the same name can produce a corrupt file reported as "ok" when the sender
  omits a hash; `purpose: photo` renames into Pictures without the no-overwrite check that Downloads gets,
  so a second `IMG_0001.jpg` destroys the first; a notification dismissed from the tray after a daemon
  restart can be suppressed for ever; `package` from the wire is unsanitised on the icon *read* path, so a
  peer can choose an arbitrary local image as a notification icon; SMS conversation and thread maps have
  no cap; a phone number that is a prefix of a known one resolves to the wrong recipient; a tombstone with
  `deleted_at = i64::MAX` poisons that note id permanently; and session liveness uses the wall clock while
  its watchdog sleeps on the monotonic one, so a clock step can kill a healthy link or preserve a dead one.

## Known rough edges

- **The mirroring window is titled "Gst GTK Wayland Sink"**, because the video element has no title
  property. Cosmetic, needs a small GTK wrapper.

## Left to do

Roughly in the order I would tackle it.

### Polish on what already exists
- **Check over the new Shell menus.** The clipboard history, notification list, media controls
  and quick-settings grid are all installed and running, but I have only confirmed they load and
  talk to the daemon — I have not looked at each one on screen. Some are probably ugly.
  *Deliberately parked:* you have said UI comes after the features work, so this waits.
- **Fold in your existing `roomcontrol` extension** so there is one indicator instead of two, and
  point its light controls through HyperHDR instead of straight at WLED.
- **Give the mirroring window a proper title.** It currently says "Gst GTK Wayland Sink" because
  the video element has no title setting; fixing it needs a small wrapper.

### Features not started
- ~~**Browser extension** — real in-page volume and seek control~~ — **built 2026-08-22**, `browser/`.
  Per-tab players, real `currentTime`/`duration`, artwork, and per-tab volume, which MPRIS cannot do at
  all. Not permanently *installed*: release Firefox refuses unsigned add-ons and the signed-XPI route
  needs the user's AMO account, so today it is a temporary load lost on restart. Still left from the
  original scope: **moving a tab between devices** (send-tab both directions).
- ~~Images in the clipboard~~ — **done**, both directions and verified byte-for-byte. Still left:
  *rich* content, meaning formatted text and HTML rather than plain text.
- **Cross-network access (Tailscale)** — so the phone and laptop can reach each other when they
  are on networks that cannot route to each other. Your office Wi-Fi is exactly this case.
- **Orbit Node firmware** for the ESP32-C3, replacing WLED: lights driven directly, screen-colour
  ambient mode.
- ~~Sound-reactive lighting~~ — **done for laptop audio.** `orbitctl ambient on` and the strip
  follows what the laptop is playing: bass red, mid green, treble blue, heavily smoothed so it
  breathes rather than strobes. Verified on the real strip — colour tracked a test tone correctly and
  the strip returned to screen-following on stop.
  Deliberately different from WLED's own sound mode, which listens to the PCB microphone and so
  reacts to typing, speech and the fan. This one takes the audio from the output monitor, so it is
  silent-proof: headphones in, lights still follow the music.
  *Still to do:* left/right split. HyperHDR's `color` command sets one colour for the whole strip, so
  per-half output needs its `image` interface instead.
- **Rotary encoder** with an on-screen dial when you turn it.
- ~~Voice control~~ — **done**, minus the wake word (needs the Node's microphone). Say a command, the laptop does it. Verified
  end to end by playing speech into the capture source: "lights blue" was heard as *"Light blue."*
  and still set the lights. The wake word belongs on the Orbit Node (its mic is the one that should
  always be listening), so for now you trigger it with `orbitctl voice listen`. There is
  deliberately no always-on microphone on the laptop.
  Ten commands: profiles, light colour, lights off, fan speed, dimmer, play/pause/next, battery,
  lock. `orbitctl voice say "<text>"` runs the same path without a microphone.
  Measured on your laptop: the model loads once in ~2 s and then each spoken command takes
  **1.5–2.1 s** to transcribe. That is the whole reason there is no AI model in the loop — one
  would add 15–25 s and make "turn off the light" pointless.
  Deliberately **not** an AI model in the loop for the same reason.
- **Document scanner** — *both halves built; the phone half is untested because the USB link
  dropped.* Tap "Scan a document", your normal camera app opens, and the photo goes to the laptop
  which straightens and cleans it. **Orbit does not ask for camera permission** — verified against
  the built APK with `aapt2 dump permissions`: the camera app takes the picture, not Orbit.
  The laptop half is fully tested: `tools/orbit-scan.py` finds the page in a skewed
  photo, straightens it, cleans it up, and can OCR it or save a PDF. Verified on a synthetic
  photo of a page lying at an angle on a dark desk: the output was upright, cropped, and
  readable by OCR. And the full path is proven through the protocol: a photo sent with
  `purpose: "scan"` arrived, was kept, and produced a straightened PNG plus a PDF with
  `cropped=true words=16`.
  What is left is one tap: "Scan a document" in the app has never been run on the device. **No
  permission is involved** — that was the point of using the system camera.
- ~~One-time-code autofill~~ — **done.** An OTP arriving on the phone is picked out of the
  notification and held for five minutes; `orbitctl otp take` gives it to you once and forgets it.
  Decoys like "order 4821 has shipped" and "12345 steps today" are correctly ignored. Reading SMS
  directly was deliberately avoided — `READ_SMS` is a restricted permission and the notification
  carries the same code at the same moment.
- **Laptop as a Bluetooth speaker** — the system side already works: your adapter advertises
  `Audio Sink` and the PipeWire bluez plugin is present. Needs a one-time Bluetooth pair from the
  phone, then Orbit-side plumbing to show it and coordinate with media handoff.
- **Long tail** — photo streaming, sticky notes, full SMS sync.

---

## Decisions worth knowing

These came up during the build and shape how things behave. None of them are bugs.

- **Nothing pretends to know what it hasn't measured.** Any figure that could not be measured
  shows as blank rather than as a plausible number. If the performance table has gaps, the gaps
  are the honest answer.
- **Every feature that cannot work explains why, in words.** Run `orbitctl limitations` to see the
  current list. Right now it says one thing: HyperHDR is not running.
- **Two features are off until you switch them on**: controlling the laptop from the phone, and
  locking the laptop when the phone leaves. Both can interrupt you if they misfire, so neither
  defaults to on.
- **The automation API needs a token** even though it only listens on your own machine. Any web
  page you have open could otherwise switch your lights, because the browser is on your machine
  too. The token is in `~/.local/state/orbit/api_token`.
- **The laptop is the gatekeeper for the ESP.** Your ESP8266 has no password on it at all, so the
  automation API is deliberately unreachable from the network — only from this laptop.
- **Notification sorting can demote but never hide.** A classifier that quietly swallows the one
  message you needed has broken trust invisibly, so it is not allowed to. What the class actually
  changes is urgency: a call gets a banner that waits for you, marketing is filed quietly in the
  tray. Both are still there.
- **Voice commands refuse rather than guess, and refuse harder for anything physical.** Real
  measured mis-hearings: "set movie mode" came out as "at movie mode", "fan speed two" as "fun
  speed 2", "desk light" as "best light". So matching is deliberately fuzzy — but a command that
  drives *hardware* has to match completely, where a software one can act on a partial match. A
  tie between two commands is always a refusal, never a coin flip, and it tells you what it heard.
  The reason is simple: a relay is wired to mains, and your own firmware warns about the brownout
  risk of switching them carelessly. Getting "pause" wrong costs nothing; getting a relay wrong
  does not.
- **`QUERY_ALL_PACKAGES` is declared on the Android app, deliberately.** It is the only broad
  permission Orbit asks for. The reason is narrow: from API 30 onward, package-visibility filtering
  makes `getApplicationInfo()` throw for any app you have not otherwise declared, so without it
  every notification would reach the laptop labelled with a bare package name like
  `com.whatsapp` and no icon. It grants no access to those apps, only their name and icon.
  It is Play-Store-restricted, so it would need justification or removal if the app were ever
  distributed rather than sideloaded.
- **Notifications are posted by the daemon, not the desktop indicator.** So they work with the
  Orbit indicator disabled, and they use the documented freedesktop interface rather than
  gnome-shell's internal one — which changed shape in three of the last five GNOME releases.
  Turn them off with `orbitctl dn off` if they are ever unwelcome.
- **Video does not travel on the same connection as messages.** It gets its own, because packing
  video into the text channel would waste a third of your bandwidth.
- **We are not compatible with KDE Connect**, on purpose. Matching it would have forced a much
  weaker way of describing what each device can do. Orbit replaces it rather than talking to it.

---

## Firmware work, 18 Aug 2026

- **Absolute relay control needed no wiring and no Arduino change.** Reading the firmware showed
  `{"ON":n}` / `{"OFF":n}` were *already* absolute: the Arduino checks its own optocouplers and only
  flips the relay when the line disagrees. That capability was reachable from schedules but the HTTP
  API only ever exposed a toggle. NodeMCU v1.5 exposes it as `/api/setRelay`, OTA'd — so the daemon
  now sends one absolute command instead of doing read-then-toggle, and the comparison happens where
  the measurement is.
- **The wire and Arduino v1.5 added the *reporting* direction**, which is what lets `orbitctl` show
  real light state and marks light-touching profiles as idempotent.
- **IR receive is now disabled** (`#define IR_RECEIVE_ENABLED 0`, one edit to revive). It was
  unused and actively harmful: 13 of the 14 log slots filled with "Noise rejected" inside one
  minute, pushing real events out of the only diagnostic surface the board has. Removing
  IRremoteESP8266 also freed **46.5 KB of flash** and 332 bytes of IRAM, which mattered — IRAM was
  at 95%. The one real loss is documented in the firmware: `{"ACremote":n}` is no longer sent when
  the *physical* AC handset is pressed, so its rolling-code index can drift if that remote is used
  again. Sending AC commands from Orbit is unaffected.
- **`limitations()` carried a comment claiming it merged the ESP integration's notes, and it never
  did.** Those notes had been invisible the whole time. Now merged, and checked live so the
  reporting gap disappeared the moment the wire went in.

## Corrections from testing at home, 18 Aug 2026

- **A documented premise turned out to be false.** RECON §6.3 and PROJECT_PLAN §1.8 both said
  WLED's HTTP API is unusable while HyperHDR streams — "the socket accepts and never responds".
  Re-measured against the real device: **12 of 12 reads and 3 of 3 writes all answered in
  15–148 ms** with streaming confirmed active. The web server does not starve.
  What is actually true is **override precedence**: with `lor = 0` the realtime UDP stream decides
  what the strip shows, so a direct write is accepted, stored, and invisible — worse than failing,
  because it looks like it worked. The decision to go through HyperHDR is unchanged; the reason
  recorded for it was wrong, and both documents now carry the measurement.
- **The active monitor at home is `HDMI-1`, not `eDP-1`.** The lid is closed and a Samsung
  LF24T35 is on HDMI. Mirroring `eDP-1` would capture a disabled panel. Verified: mirroring
  `HDMI-1` produced a 1920×1080 frame.
- **The mic and rotary encoder already exist on the PCB** (INMP441 on GPIO 4/5/6, encoder on
  GPIO 0/1/7). WLED uses only the encoder's *button*; the rotation is wired and unused. So the
  hardware for sound-reactive lighting and the rotary dial is already there — those tasks are
  firmware and software, not construction.
- **HyperHDR has to run inside the graphical session**, not as a system daemon, because Wayland
  capture goes through the PipeWire portal. A user unit is now written to
  `~/.config/systemd/user/hyperhdr.service` but deliberately not enabled — that is your call.

## Where each phase stands

| Phase | State |
|---|---|
| 0 — Prove the risky parts are possible | Complete |
| 1 — Connection, pairing, plugin framework | Complete |
| 2 — The look | Indicator done; menus need a visual pass; `roomcontrol` not folded in |
| 3 — Everyday features | Done, except clipboard *rich* content. Browser extension built 2026-08-22 (`browser/`); permanent install needs AMO signing. |
| 4 — Automation | **Complete and verified on real hardware.** One profile drives the strip and the fan together. Absolute relay control still waits on your `/api/state` firmware call |
| 5 — Screen, camera, remote control | Complete |
| 6+ — Node, sound, voice, long tail | Not started |
