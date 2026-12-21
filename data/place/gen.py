#!/usr/bin/env python3
"""Makes cities.txt from the public-domain tz database on this computer (D138): every zone's city with its
place and today's rule, then the big cities in more.txt that have no zone of their own. Run by hand when the
tz database changes: python3 data/place/gen.py > data/place/cities.txt"""
import datetime, os, sys, zoneinfo

ROOT = "/usr/share/zoneinfo"
HERE = os.path.dirname(os.path.abspath(__file__))


def degrees(s):
    """+DDMM[SS]+DDDMM[SS] to (lat, lon)."""
    cut = max(s.rfind("+"), s.rfind("-"))
    out = []
    for part, d in ((s[:cut], 2), (s[cut:], 3)):
        sign = -1 if part[0] == "-" else 1
        digits = part[1:]
        deg, minutes, sec = int(digits[:d]), int(digits[d:d + 2]), int(digits[d + 2:] or 0)
        out.append(sign * (deg + minutes / 60 + sec / 3600))
    return out


def rule(zone):
    """The POSIX rule in the zone file's last line, if it says what the zone does through next year."""
    with open(os.path.join(ROOT, zone), "rb") as f:
        text = f.read().rstrip(b"\n").rsplit(b"\n", 1)[-1].decode()
    return text


countries = {}
for line in open(os.path.join(ROOT, "iso3166.tab")):
    if not line.startswith("#"):
        code, name = line.rstrip("\n").split("\t")
        countries[code] = name

version = open(os.path.join(ROOT, "tzdata.zi")).readline().split()[-1]
rows, rules = [], {}
for line in open(os.path.join(ROOT, "zone1970.tab")):
    if line.startswith("#"):
        continue
    codes, place, zone = line.rstrip("\n").split("\t")[:3]
    if zone.startswith("Antarctica/"):
        continue
    lat, lon = degrees(place)
    rules[zone] = rule(zone)
    name = zone.rsplit("/", 1)[-1].replace("_", " ")
    rows.append((name, countries[codes.split(",")[0]], lat, lon, zone))
for line in open(os.path.join(HERE, "more.txt")):
    line = line.strip()
    if line and not line.startswith("#"):
        name, code, lat, lon, zone = line.split("|")
        rules.setdefault(zone, rule(zone))
        rows.append((name, countries[code], float(lat), float(lon), zone))

import time

START = datetime.datetime(2026, 12, 1, tzinfo=datetime.timezone.utc)


def by_rule(r, t):
    os.environ["TZ"] = r
    time.tzset()
    return time.localtime(t.timestamp()).tm_gmtoff


def before(zone, r):
    """Where the database still differs from the rule (a change already decided): the fixed offset until then
    and the second the rule takes over. Empty when the rule holds from START on."""
    z = zoneinfo.ZoneInfo(zone)
    off = lambda t: int(t.astimezone(z).utcoffset().total_seconds())
    wrong = [h for h in range(0, 3 * 365 * 24) if off(START + datetime.timedelta(hours=h)) != by_rule(r, START + datetime.timedelta(hours=h))]
    if not wrong:
        return ""
    fixed = {off(START + datetime.timedelta(hours=h)) for h in wrong}
    if wrong != list(range(wrong[-1] + 1)) or len(fixed) != 1:
        sys.exit(f"{zone}: the rule {r} and the database differ in more than one stretch")
    t = START + datetime.timedelta(hours=wrong[-1])
    while off(t) != by_rule(r, t):
        t += datetime.timedelta(minutes=1)
    return f"|{fixed.pop()}|{int(t.timestamp())}"


extra = {zone: before(zone, r) for zone, r in rules.items()}
print(f"# Cities with their place and time zone rule (D138). Made by data/place/gen.py from tz database {version}")
print("# (public domain) and data/place/more.txt; do not edit by hand.")
print("# name|country|latitude|longitude|rule (POSIX TZ: today's rule, no history)[|seconds east|until]")
print("# The last two only where a change is already decided: that fixed offset holds until that second.")
for name, country, lat, lon, zone in sorted(rows):
    print(f"{name}|{country}|{lat:.2f}|{lon:.2f}|{rules[zone]}{extra[zone]}")

# What the database says around every change in the years ahead, for the Rust test (not derived from the rules).
with open(os.path.join(HERE, "checks.txt"), "w") as f:
    f.write("# rule|seconds since 1970|seconds east of UTC: the tz database's own answer. Made by gen.py.\n")
    seen = set()
    for zone, r in sorted(rules.items()):
        if r in seen:
            continue
        seen.add(r)
        z = zoneinfo.ZoneInfo(zone)
        off = lambda t: int(t.astimezone(z).utcoffset().total_seconds())
        first = int(extra[zone].split("|")[2]) if extra[zone] else int(START.timestamp())
        t0 = datetime.datetime.fromtimestamp(first, datetime.timezone.utc).replace(minute=0, second=0)
        t0 += datetime.timedelta(hours=1)
        points = [t0, t0 + datetime.timedelta(days=200)]
        for h in range(0, 4 * 365 * 24):
            a, b = t0 + datetime.timedelta(hours=h), t0 + datetime.timedelta(hours=h + 1)
            if off(a) != off(b):
                while off(a + datetime.timedelta(minutes=1)) == off(a):
                    a += datetime.timedelta(minutes=1)
                a += datetime.timedelta(minutes=1)
                points += [a - datetime.timedelta(seconds=1), a]
        # New year's midnight by both clocks: where a rule's year turns.
        for y in (2028, 2029):
            ny = datetime.datetime(y, 1, 1, tzinfo=datetime.timezone.utc)
            points += [ny + datetime.timedelta(hours=k) for k in (-14, -1, 0, 1, 12)]
        for t in sorted(set(points)):
            f.write(f"{r}|{int(t.timestamp())}|{off(t)}\n")
