#!/usr/bin/env python3
"""
orbit-lift — where the workout log goes to be looked at.

The phone is the source of truth and stays that way; this is a **view**, never an author. It accepts
a push of the phone's rows, stores them, and serves the graphs `WORKOUT_APP.md` §6 phase 3 asked for.

## Why the hub rather than the laptop

The original plan put this on the laptop beside Barycentre. The hub did not exist then. It does now,
it never sleeps, and it is on the tailnet — so the log is reachable from the gym, not only from the
desk. Nothing about the phone app changes as a result; it posts to an address either way.

## One-way, and that is the reliability decision

Sync is a push from the phone. Nothing here ever writes back. There is no merge, so there is no
conflict resolution to get wrong, so there is no way to lose a set to one. `POST /sync` replaces the
stored copy wholesale, because the phone's database is the whole truth and a partial merge would
invent a state neither side had.
"""
import http.server, json, os, sqlite3, time, urllib.parse
from datetime import date, timedelta

DB   = os.environ.get("ORBIT_LIFT_DB", "/opt/orbit-voice/lift.db")
PORT = int(os.environ.get("ORBIT_LIFT_PORT", "8773"))

def conn():
    c = sqlite3.connect(DB)
    c.row_factory = sqlite3.Row
    return c

def init():
    with conn() as c:
        c.executescript("""
        CREATE TABLE IF NOT EXISTS exercise(id INTEGER PRIMARY KEY, name TEXT, muscle TEXT);
        CREATE TABLE IF NOT EXISTS session(id INTEGER PRIMARY KEY, day TEXT UNIQUE,
                                           started_at INTEGER, ended_at INTEGER);
        CREATE TABLE IF NOT EXISTS set_entry(id INTEGER PRIMARY KEY, session_id INTEGER,
                                             exercise_id INTEGER, set_no INTEGER, reps INTEGER,
                                             weight REAL, note TEXT, logged_at INTEGER);
        CREATE TABLE IF NOT EXISTS bodyweight(day TEXT PRIMARY KEY, kg REAL);
        CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT);
        CREATE INDEX IF NOT EXISTS ix_set_ex ON set_entry(exercise_id);
        CREATE INDEX IF NOT EXISTS ix_set_se ON set_entry(session_id);
        """)

def e1rm_sql(w="s.weight", r="s.reps"):
    # Epley, chosen against this user's own rep distribution — see WORKOUT_APP.md §7.1.
    return f"({w} * (1.0 + {r}/30.0))"

def summary():
    with conn() as c:
        q = lambda s, *a: c.execute(s, a).fetchone()
        sets = q("SELECT COUNT(*) n, COALESCE(SUM(weight*reps),0) v FROM set_entry")
        days = [r["day"] for r in c.execute("SELECT day FROM session ORDER BY day")]
        by_muscle = [dict(r) for r in c.execute(f"""
            SELECT e.muscle, COUNT(*) sets, SUM(s.weight*s.reps) volume
            FROM set_entry s JOIN exercise e ON e.id=s.exercise_id
            JOIN session ss ON ss.id=s.session_id
            WHERE ss.day >= ? GROUP BY e.muscle ORDER BY volume DESC""",
            ((date.today() - timedelta(days=28)).isoformat(),))]
        top = [dict(r) for r in c.execute(f"""
            SELECT e.name, COUNT(*) sets, MAX({e1rm_sql()}) best_e1rm, MAX(s.weight) heaviest
            FROM set_entry s JOIN exercise e ON e.id=s.exercise_id
            GROUP BY e.id ORDER BY sets DESC LIMIT 12""")]
        bw = [dict(r) for r in c.execute("SELECT day, kg FROM bodyweight ORDER BY day")]
        synced = q("SELECT v FROM meta WHERE k='synced_at'")
    return {"sets": sets["n"], "tonnage_kg": round(sets["v"] or 0),
            "sessions": len(days), "first": days[0] if days else None,
            "last": days[-1] if days else None,
            "by_muscle_28d": by_muscle, "top_exercises": top, "bodyweight": bw,
            "synced_at": synced["v"] if synced else None}

def history(name):
    with conn() as c:
        return [dict(r) for r in c.execute(f"""
            SELECT ss.day, MAX({e1rm_sql()}) e1rm, SUM(s.weight*s.reps) volume, MAX(s.weight) top
            FROM set_entry s JOIN exercise e ON e.id=s.exercise_id
            JOIN session ss ON ss.id=s.session_id
            WHERE e.name = ? GROUP BY ss.day ORDER BY ss.day""", (name,))]

def ingest(payload):
    """Replace the stored copy. Wholesale, deliberately — see the module note."""
    with conn() as c:
        c.execute("BEGIN")
        for t in ("set_entry", "session", "exercise", "bodyweight"):
            c.execute(f"DELETE FROM {t}")
        for e in payload.get("exercises", []):
            c.execute("INSERT INTO exercise(id,name,muscle) VALUES(?,?,?)",
                      (e["id"], e["name"], e.get("muscle", "")))
        for s in payload.get("sessions", []):
            c.execute("INSERT INTO session(id,day,started_at,ended_at) VALUES(?,?,?,?)",
                      (s["id"], s["day"], s.get("started_at"), s.get("ended_at")))
        for s in payload.get("sets", []):
            c.execute("""INSERT INTO set_entry(id,session_id,exercise_id,set_no,reps,weight,note,logged_at)
                         VALUES(?,?,?,?,?,?,?,?)""",
                      (s.get("id"), s["session_id"], s["exercise_id"], s.get("set_no", 1),
                       s["reps"], s["weight"], s.get("note"), s.get("logged_at")))
        for b in payload.get("bodyweight", []):
            c.execute("INSERT OR REPLACE INTO bodyweight(day,kg) VALUES(?,?)", (b["day"], b["kg"]))
        c.execute("INSERT OR REPLACE INTO meta(k,v) VALUES('synced_at',?)",
                  (time.strftime("%Y-%m-%d %H:%M:%S"),))
        c.execute("COMMIT")
    return summary()

class H(http.server.BaseHTTPRequestHandler):
    def _s(self, code, obj, ctype="application/json"):
        b = (json.dumps(obj, indent=1) if ctype == "application/json" else obj).encode()
        self.send_response(code); self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)

    def do_POST(self):
        u = urllib.parse.urlparse(self.path)
        if u.path != "/sync":
            return self._s(404, {"error": "POST /sync only"})
        n = int(self.headers.get("Content-Length", 0))
        try:
            payload = json.loads(self.rfile.read(n).decode())
        except Exception as e:
            return self._s(400, {"ok": False, "error": f"bad json: {e}"})
        try:
            return self._s(200, {"ok": True, **ingest(payload)})
        except Exception as e:
            return self._s(500, {"ok": False, "error": str(e)})

    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        if u.path == "/summary":
            return self._s(200, summary())
        if u.path == "/history":
            name = q.get("name", [""])[0]
            if not name: return self._s(400, {"error": "?name=<exercise>"})
            return self._s(200, {"name": name, "points": history(name)})
        if u.path in ("/", "/ui"):
            return self._s(200, PAGE, "text/html; charset=utf-8")
        return self._s(404, {"try": ["/ui", "/summary", "/history?name=...", "POST /sync"]})

    def log_message(self, *a): pass

PAGE = "<!doctype html><title>Lift</title><body style='background:#0A0A0F;color:#F2F2F7;font:14px system-ui;padding:24px'><h1>Lift</h1><p id=s>loading…</p><script>fetch('/summary').then(r=>r.json()).then(d=>{document.getElementById('s').textContent=d.sets+' sets · '+d.sessions+' sessions · '+Math.round(d.tonnage_kg/1000)+'t · last '+d.last})</script></body>"

if __name__ == "__main__":
    init()
    http.server.ThreadingHTTPServer(("0.0.0.0", PORT), H).serve_forever()
