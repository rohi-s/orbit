# Names

Working list for the parts of Orbit a person actually touches. **Nothing here is settled except where it
says so** — this is a menu to argue with, not a decision.

## The rule, because it is what makes Orbit and Barycentre work

> **An ordinary-sounding English word that is also a real orbital, astronomical or navigational term.**

That is the whole filter, and it came from the user's own reasoning: *"orbit is technical but also common
and has a nice ring to it. barycentre is the same, sounds sinple but is in deep connetion with the term
orbit."*

So a name has to pass twice. It must be sayable by someone who has never read the code — no jargon, no
invented compounds, nothing that needs a footnote — **and** it must mean the thing it is naming, in the
domain the project is named after. A word that only sounds clever fails. A word that is merely accurate and
awkward also fails.

Two useful consequences: **the poetic option is sometimes also the literal one** (Earthshine below is
exactly the phenomenon a bias light produces), and **the plainest option is often the weakest** — Deck,
Reflection and Satellite are all perfectly clear and connected to nothing.

## Adopt first — the ones you would say daily

| Part | Name | Why it means that |
|---|---|---|
| The laptop-hosted control page | **Barycentre** | The point two bodies mutually orbit. A hub for a phone, a laptop and two microcontrollers *is* that point. **Settled** — the user's own suggestion. |
| The top-bar capsule | **Zenith** | The point directly overhead. It is literally at the top of the screen. |
| The phone app | **Wanderer** | *Planet* is Greek for wanderer. The phone is the body that moves while the laptop stays — the actual relationship, not a metaphor. |
| The ESP8266 — relays, fan, mains | **Relay** | It drives relays, and a relay is also a hop that passes something on. Both meanings true at once. |
| The LED strip | **Halo** | A ring of light, and a real optical phenomenon. Describes the object rather than its role, which is why it beats "Node". |

## Strong, but adopt when they come up

| Part | Name | Why it means that |
|---|---|---|
| Screen-following bias light | **Earthshine** | The faint glow on the moon's dark side, lit by light reflected *from Earth*. That is precisely a bias light: your wall lit by light bounced off your screen. |
| The popup under the capsule | **Orrery** | A working mechanical model of orbiting bodies. A small panel showing all your devices at once is exactly an orrery. |
| Schedules / alarms | **Almanac** | A book of dates and astronomical tables. Friendlier and more accurate than *Ephemeris*, which is a table of one body's future positions and reads stiff. |
| The browser extension | **Probe** | A small craft sent out to gather data and report home. Its job, in one word. |
| Performance figures | **Telemetry** | Spacecraft data sent back. Common enough to need no explanation. |
| The bottom tab bar | **Nadir** | The point directly below — the exact opposite of Zenith. Pairs with it for free. |

## The wider palette — unclaimed, offered without argument

Ideas for parts that have no name yet. Some are better than others on purpose; the point is range.

| Candidate | Means | Could name |
|---|---|---|
| **Conjunction** | Two bodies appearing close together | **Pairing** — two devices coming together. Very apt. |
| **Perigee** | Closest approach in an orbit | **Proximity lock** — the feature is literally about being near. |
| **Apogee** | Farthest point | The away/absent state |
| **Eclipse** | One body blocking another's light | **Do Not Disturb** — blocking what would otherwise reach you |
| **Penumbra** | The partial shadow at a shadow's edge | Night light, or the dimmed state |
| **Sextant** | Instrument for fixing your position | **The link-quality probe** — an instrument that measures where you are |
| **Reckoning** | As in dead reckoning: navigating by estimate before confirmation | **The optimistic UI layer** — acting on a guess, then correcting. Unusually exact. |
| **Parallax** | The apparent shift of a thing seen from two places | **Mirroring** — the same screen from another position |
| **Logbook** | The running record kept on a voyage | **Clipboard history** |
| **Spectrum** | The spread of frequencies | The audio-reactive modes, which are literally FFT bands |
| **Epoch** | A reference instant that measurements are counted from | Time sync, or the session's start |
| **Anomaly** | In orbital mechanics, a position angle; in English, something odd | The limitations list, or the notification classifier's outliers |
| **Transit** | A body crossing in front of another; also just travel | File transfer, or the phone in motion |
| **Waypoint** | A marked point on a route | Sticky notes |
| **Aurora** | Light in the sky | The strip's effects |
| **Umbra** | The deep, total part of a shadow | Full silence / hard DND |
| **Ingress / Egress** | Entering and leaving a transit | The two directions of a transfer or a stream |
| **Meridian** | A reference line everything is measured against | The clock, or the profiles baseline |
| **Libration** | The slow wobble of a body as seen from another | The idle animation |
| **Drift** | Slow uncommanded movement | Reconnect and roaming behaviour |
| **Culmination** | The moment a body reaches its highest point | A completed transfer or finished job |

## Rejected, and why — so they are not re-proposed

* **Ephemeris** — accurate but stiff; *Almanac* says the same thing warmly. Superseded.
* **Deck** — plain and clear, connected to nothing. Fine as a fallback for *Orrery*, not as a first choice.
* **Albedo** — the fraction of light a body reflects. Apt and short, but *Earthshine* is the actual
  phenomenon rather than the property, and is the plainer-sounding of the two. Keep as the fallback.
* **Satellite** — for the phone. Obvious, techy, and says nothing *Wanderer* does not say better.
* **Corona** — the glow around a body, and a genuinely good fit for a bias light. Unusable for reasons
  that have nothing to do with astronomy.
* **Syzygy**, **Occultation**, **Armillary**, **Gnomon**, **Limb** — all real, all apt somewhere, all fail
  the first half of the rule. A name nobody can say or spell is a name nobody uses.
* **Terminator** — the day/night boundary on a planet, and a lovely fit for a light/dark divide. Owned by a
  film.

## One caution, worth keeping at the bottom of this file

**Naming has a cost.** Every name is something to learn, and it only earns its place if it replaces a phrase
you would otherwise say often. Five names people use beat fifteen they have to look up — and a name that
does not map cleanly makes conversation *harder*, which is the opposite of the point.

So: name the surfaces a person touches, and leave the internals descriptive. Nobody says *"the Barycentre
cannot reach the Relay's optocouplers"* and means it more clearly than the plain version.
