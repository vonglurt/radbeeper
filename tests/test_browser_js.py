# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Paul Richeson
"""The frame browser's javascript: a second decoder, pinned to the first.

WHY THIS SUITE EXISTS AT ALL. src/browser.js carries its own copy of the
frame decoder and its own copy of the spectrum, forty lines and a hundred
that already exist in src/frames.js and src/analysis.rs. That duplication is
deliberate -- see the head of src/browser.js for why the browser page cannot
share the file that is byte-locked to the Python's embedded copy -- and the
condition of keeping it is that nothing here is allowed to drift:

  1. The two javascript decoders read the same fixture to the same frames.
     A change to one that the other does not get is a page that shows
     different bytes than the audit page shows, from the same file.

  2. The browser's spectrum is the reference implementation's spectrum. The
     monitor draws this while the counter is running and this page draws it
     from the record afterwards; a page that disagreed would be describing
     seconds that nothing else describes that way. The Python is the
     reference the Rust was ported from, so it is what the javascript is
     measured against here.

Node is a convenience, not a dependency of this project: every test that
needs it is skipped and not failed when it is absent.
"""
import importlib.machinery
import importlib.util
import json
import math
import os
import random
import re
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BROWSER = os.path.join(ROOT, "src", "browser.js")
VIEWER = os.path.join(ROOT, "src", "frames.js")
FIXTURE = os.path.join(ROOT, "tests", "fixtures", "frames.bin")

SPEC = importlib.util.spec_from_loader(
    "radbeeper", importlib.machinery.SourceFileLoader(
        "radbeeper", os.path.join(ROOT, "radbeeper")))
radbeeper = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(radbeeper)


def node():
    """The node binary, or None -- a convenience here, not a dependency."""
    for name in ("node", "nodejs"):
        try:
            subprocess.run([name, "--version"], capture_output=True, timeout=20,
                           check=True)
            return name
        except (OSError, subprocess.SubprocessError):
            continue
    return None


class TestTheBrowserRunsFromAScriptTag(unittest.TestCase):
    """No bundler, no network, and nothing that can end its own element."""

    def setUp(self):
        with open(BROWSER, encoding="utf-8") as f:
            self.source = f.read()

    def test_there_is_no_module_syntax(self):
        lines = self.source.split("\n")
        for pattern in (r"^\s*import\s", r"^\s*export\s", r"\bimport\s*\(",
                        r"^\s*(?:var|let|const)?\s*\w*\s*=?\s*require\s*\("):
            found = [n + 1 for n, line in enumerate(lines)
                     if re.search(pattern, line) and "typeof module" not in line]
            # The one hook is the test export at the bottom, guarded by a
            # `typeof module` check.
            self.assertEqual([n for n in found if n < len(lines) - 12], [],
                             "module syntax at line(s) %s -- the browser has to "
                             "run from a <script> tag off a file:// URL" % found)

    def test_nothing_can_close_the_script_element(self):
        self.assertNotIn("</script", self.source)

    def test_it_reaches_for_no_network(self):
        """A page saved to a disk browses its own frames with the wire out."""
        self.assertNotIn("http://", self.source)
        self.assertNotIn("https://", self.source)

    def test_the_page_embeds_this_file_and_not_a_copy_of_it(self):
        """The Rust compiles it in; nothing may paste a second copy."""
        with open(os.path.join(ROOT, "src", "browser.rs"), encoding="utf-8") as f:
            rust = f.read()
        self.assertIn('include_str!("browser.js")', rust)


class TestTheTwoDecodersAgree(unittest.TestCase):
    """src/frames.js and src/browser.js, on the same bytes."""

    @classmethod
    def setUpClass(cls):
        cls.NODE = node()
        if cls.NODE is None:
            raise unittest.SkipTest("no node to run the javascript against")
        if not os.path.exists(FIXTURE):
            raise unittest.SkipTest("no frame fixture -- "
                                    "RB_WRITE_FIXTURE=1 cargo test --test frames_fixture")

    def run_js(self, body):
        out = subprocess.run([self.NODE, "-e", body], capture_output=True,
                             text=True, timeout=60)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        return out.stdout.strip()

    def test_the_same_fixture_decodes_to_the_same_frames(self):
        got = self.run_js(
            "var a = require(%s), b = require(%s), fs = require('fs');\n"
            "var buf = new Uint8Array(fs.readFileSync(%s));\n"
            "function norm(f) { return {seq: f.seq, started: f.started,\n"
            "  suspect: f.suspect, key: f.key, link: f.link, samples: f.samples}; }\n"
            "console.log(JSON.stringify({viewer: a.readFrames(buf).map(norm),\n"
            "  browser: b.readFrames(buf).map(norm)}));"
            % (json.dumps(VIEWER), json.dumps(BROWSER), json.dumps(FIXTURE)))
        both = json.loads(got)
        self.assertTrue(both["viewer"], "the fixture decoded to nothing")
        self.assertEqual(
            both["browser"], both["viewer"],
            "src/browser.js and src/frames.js read the same file differently")

    def test_a_damaged_frame_costs_one_frame_here_too(self):
        """The scan-forward recovery is part of the format, not of one reader."""
        got = self.run_js(
            "var b = require(%s), fs = require('fs');\n"
            "var buf = new Uint8Array(fs.readFileSync(%s));\n"
            "var whole = b.readFrames(buf).length;\n"
            "var hurt = buf.slice(0); hurt[8] ^= 0xff;\n"
            "console.log(JSON.stringify([whole, b.readFrames(hurt).length]));"
            % (json.dumps(BROWSER), json.dumps(FIXTURE)))
        whole, hurt = json.loads(got)
        self.assertGreater(whole, 1)
        self.assertLess(hurt, whole, "damaging a frame cost nothing")
        self.assertGreaterEqual(hurt, whole - 2,
                                "one damaged frame took more than its neighbour")


class TestTheSpectrumIsTheReferenceSpectrum(unittest.TestCase):
    """The browser's FFT against the Python the Rust was ported from."""

    @classmethod
    def setUpClass(cls):
        cls.NODE = node()
        if cls.NODE is None:
            raise unittest.SkipTest("no node to run the javascript against")

    def counts(self, n, seed, period=None):
        """Deterministic arrivals, optionally with something periodic in them."""
        rng = random.Random(seed)
        out = []
        for i in range(n):
            lam = 4.0
            if period:
                lam += 3.0 * (1 if (i % period) < period // 2 else 0)
            # A small Poisson draw, by inversion -- the exact generator does
            # not matter, only that both sides see the same integers.
            k, p, target = 0, math.exp(-lam), rng.random()
            acc = p
            while acc < target and k < 40:
                k += 1
                p *= lam / k
                acc += p
            out.append(k)
        return out

    def from_js(self, counts):
        out = subprocess.run(
            [self.NODE, "-e",
             "var b = require(%s);\n"
             "var s = b.spectrumOf(%s);\n"
             "console.log(JSON.stringify(s && {window: s.window, runs: s.runs,\n"
             "  loudest: s.loudest, chanceMax: s.chanceMax, period: s.period,\n"
             "  suspect: s.suspect, relative: s.relative}));"
             % (json.dumps(BROWSER), json.dumps(counts))],
            capture_output=True, text=True, timeout=120)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        return json.loads(out.stdout.strip())

    def from_python(self, counts):
        ladder = radbeeper.SpectrumLadder()
        for c in counts:
            ladder.add(c)
        spec = ladder.best()
        if not spec.runs:
            return None
        rel = spec.relative()
        top, where = spec.loudest()
        return {"window": spec.window, "runs": spec.runs,
                "loudest": [top, where], "chanceMax": spec.chance_max(),
                "period": spec.period(where),
                "suspect": bool(top and top >= spec.chance_max() * 1.25),
                "relative": rel}

    def same(self, counts, why):
        js, py = self.from_js(counts), self.from_python(counts)
        self.assertIsNotNone(py, why)
        self.assertIsNotNone(js, why)
        self.assertEqual(js["window"], py["window"], why)
        self.assertEqual(js["runs"], py["runs"], why)
        self.assertEqual(js["loudest"][1], py["loudest"][1],
                         "%s: a different bin is the loudest" % why)
        self.assertEqual(js["suspect"], py["suspect"],
                         "%s: the two disagree about whether this is flat" % why)
        for name in ("chanceMax", "period"):
            self.assertAlmostEqual(js[name], py[name], places=9, msg=why)
        self.assertEqual(len(js["relative"]), len(py["relative"]), why)
        for i, (a, b) in enumerate(zip(js["relative"], py["relative"])):
            self.assertAlmostEqual(a, b, places=8,
                                   msg="%s: bin %d differs" % (why, i))

    def test_a_quiet_counter_is_flat_in_both(self):
        self.same(self.counts(600, seed=11), "600 seconds of ordinary decay")

    def test_a_period_in_the_arrivals_is_found_by_both(self):
        """The case the flag exists for: both must see the same line."""
        counts = self.counts(600, seed=12, period=64)
        self.same(counts, "600 seconds with a 64-second square wave in them")
        self.assertTrue(self.from_python(counts)["suspect"],
                        "the fixture for this test is not actually periodic")

    def test_too_few_seconds_says_so_rather_than_guessing(self):
        self.assertIsNone(self.from_js(self.counts(40, seed=13)))


class TestTheReadoutSaysWhatTheRecordHolds(unittest.TestCase):
    """The per-second readout, which is the same one the terminal prints."""

    @classmethod
    def setUpClass(cls):
        cls.NODE = node()
        if cls.NODE is None:
            raise unittest.SkipTest("no node to run the javascript against")

    def digits(self, samples, per_line=None):
        arg = "" if per_line is None else ", %d" % per_line
        out = subprocess.run(
            [self.NODE, "-e",
             "var b = require(%s);\n"
             "console.log(JSON.stringify(b.digits({samples: %s}%s)));"
             % (json.dumps(BROWSER), json.dumps(samples), arg)],
            capture_output=True, text=True, timeout=60)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        return json.loads(out.stdout.strip())

    def test_an_ordinary_second_is_one_character(self):
        got = self.digits([[0, 0], [1, 1], [1, 9], [1, 10], [1, 35]])
        self.assertEqual(got, ["019az"])

    def test_a_gap_is_drawn_as_a_gap_and_not_as_a_zero(self):
        """A second the counter was away is not a second it counted nothing."""
        got = self.digits([[0, 1], [4, 2]])
        self.assertEqual(got, ["1...2"])

    def test_a_busy_counter_gets_its_numbers_written_out(self):
        """Above 35 a character grid says the same thing about every second.

        This is the whole reason the readout has a second form: a counter on
        a real source put 150 in every second of the frames this was written
        against, and every one of them rendered as `+`.
        """
        got = self.digits([[0, 40], [1, 150], [1, 7]], per_line=60)
        self.assertEqual(len(got), 1)
        self.assertEqual(got[0].split(), ["40", "150", "7"])


def poisson(rng, lam):
    """A small Poisson draw by inversion, off a seeded random.Random."""
    k, p, target = 0, math.exp(-lam), rng.random()
    acc = p
    while acc < target and k < 60:
        k += 1
        p *= lam / k
        acc += p
    return k


class TestTheScaleIsTheReadersChoice(unittest.TestCase):
    """The second-by-second chart's y axis: modes, symlog, zoom and ticks.

    The top of that chart used to be the tallest second in view, worked out
    again at every pan, so the bars rescaled under the reader. These pin the
    pure functions the chart is now drawn from -- the drawing itself needs a
    canvas, and what it draws is decided here.
    """

    @classmethod
    def setUpClass(cls):
        cls.NODE = node()
        if cls.NODE is None:
            raise unittest.SkipTest("no node to run the javascript against")

    def js(self, expr):
        out = subprocess.run(
            [self.NODE, "-e",
             "var b = require(%s);\nconsole.log(JSON.stringify(%s));"
             % (json.dumps(BROWSER), expr)],
            capture_output=True, text=True, timeout=60)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        return json.loads(out.stdout.strip())

    @staticmethod
    def frame(counts):
        """A frame of one sample a second, as series() reads it."""
        return {"samples": [[0 if i == 0 else 1, c] for i, c in enumerate(counts)]}

    @staticmethod
    def background(n, seed, lam=0.7):
        rng = random.Random(seed)
        return [poisson(rng, lam) for _ in range(n)]

    def tops(self, counts, mode, views, zoom=1):
        return self.js(
            "%s.map(function (v) { return b.yTop(b.series(%s), v, %s, %s); })"
            % (json.dumps(views), json.dumps(self.frame(counts)),
               json.dumps(mode), json.dumps(zoom)))

    def test_the_default_holds_still_while_the_reader_pans(self):
        counts = [1] * 100
        counts[50] = 20
        views = [{"from": 0, "to": 30}, {"from": 40, "to": 60},
                 {"from": 0, "to": 99}]
        frame = [t["top"] for t in self.tops(counts, "frame", views)]
        self.assertEqual(len(set(frame)), 1, "the frame scale moved: %s" % frame)
        self.assertGreaterEqual(frame[0], 20)
        fit = [t["top"] for t in self.tops(counts, "fit", views)]
        self.assertLess(fit[0], fit[1], "fit is meant to follow the view")

    def test_robust_clips_a_lone_burst_and_names_it(self):
        """November's 9507 in a half minute of ones and twos, as a frame."""
        counts = self.background(600, seed=21)
        counts[300] = 9507
        robust, = self.tops(counts, "robust", [{"from": 0, "to": 599}])
        frame, = self.tops(counts, "frame", [{"from": 0, "to": 599}])
        self.assertTrue(robust["outlier"])
        self.assertLessEqual(robust["top"], 10,
                             "the ordinary seconds are still flattened")
        self.assertEqual(robust["clipped"], 1, "only the burst should be clipped")
        self.assertEqual(robust["peak"], 9507, "the burst is still in the record")
        self.assertGreaterEqual(frame["top"], 9507)
        self.assertEqual(frame["clipped"], 0)
        words = self.js("b.scaleCaption(Object.assign(%s, {mode: 'robust', "
                        "scale: 'lin', knee: 0.7}))" % json.dumps(robust))
        self.assertIn("9507", words)
        self.assertIn("clipped", words)

    def test_robust_leaves_ordinary_counting_alone(self):
        """A tail is not an outlier: no caret on a frame that is all counting."""
        for seed in range(30, 40):
            counts = self.background(900, seed=seed)
            robust, = self.tops(counts, "robust", [{"from": 0, "to": 899}])
            frame, = self.tops(counts, "frame", [{"from": 0, "to": 899}])
            self.assertFalse(robust["outlier"], "seed %d" % seed)
            self.assertEqual(robust["top"], frame["top"], "seed %d" % seed)
            self.assertEqual(robust["clipped"], 0, "seed %d" % seed)

    def test_the_top_is_the_reports_round_number(self):
        """The same ladder as nice_ceiling in src/export.rs, and its test."""
        got = self.js("[0, 37, 100, 101, 0.3, 9507].map(b.niceCeiling)")
        self.assertEqual(got[:4], [1, 40, 100, 150])
        self.assertAlmostEqual(got[4], 0.3)
        self.assertEqual(got[5], 10000)

    def test_heights_run_from_nought_to_the_top_in_both_scales(self):
        got = self.js(
            "['lin', 'symlog'].map(function (s) { return [0, 1, 2, 5, 40, 41, 900]"
            ".map(function (v) { return b.yFrac(v, 40, s, 0.7); }); })")
        for scale, fracs in zip(("lin", "symlog"), got):
            self.assertEqual(fracs[0], 0, "%s: nought is not at the foot" % scale)
            self.assertEqual(fracs[4], 1, "%s: the top is not at the top" % scale)
            self.assertEqual(fracs[5:], [1, 1], "%s: above the top is clipped" % scale)
            self.assertEqual(fracs[:5], sorted(fracs[:5]), scale)
        self.assertGreater(got[1][1], 4 * got[0][1],
                           "symlog should lift a one off the floor")

    def test_the_ticks_are_numbers_somebody_would_say(self):
        lin = self.js("b.yTicks(40, 'lin', 0.7)")
        self.assertEqual([t["v"] for t in lin], [0, 10, 20, 30, 40])
        sym = self.js("b.yTicks(10000, 'symlog', 0.7)")
        values = [t["v"] for t in sym]
        self.assertEqual(values[0], 0)
        for v in values[1:]:
            lead = v / 10 ** math.floor(math.log10(v) + 1e-9)
            self.assertIn(round(lead, 9), (1, 2, 5), "%s is not a mark of log paper" % v)
        fracs = [t["f"] for t in sym]
        for a, b in zip(fracs, fracs[1:]):
            self.assertGreaterEqual(b - a, 0.14 - 1e-9, "two labels collide")
        self.assertGreater(len(values), 3, "symlog over four decades with no marks")

    def test_the_y_zoom_stops_where_it_stops_doing_anything(self):
        got = self.js(
            "(function () { var z = 1, ins = [], outs = [];\n"
            "  for (var i = 0; i < 40; i++) { z = b.zoomY(z, -1, 8); ins.push(z); }\n"
            "  for (i = 0; i < 80; i++) { z = b.zoomY(z, 1, 8); outs.push(z); }\n"
            "  return [Math.max.apply(null, ins), Math.min.apply(null, outs),\n"
            "          b.zoomY(2, 0, 8)]; })()")
        most, least, still = got
        self.assertAlmostEqual(most, 8, msg="zoomed past a top of one count")
        self.assertAlmostEqual(least, 1 / 16)
        self.assertEqual(still, 2, "a turn of nothing changed the zoom")
        zoomed, = self.tops([1, 2, 3, 40], "frame", [{"from": 0, "to": 3}], zoom=4)
        self.assertEqual(zoomed["top"], zoomed["base"] / 4)
        self.assertEqual(zoomed["clipped"], 1)

    def test_shift_and_a_sideways_wheel(self):
        got = self.js(
            "[b.wheelDelta({deltaY: 0, deltaX: -3}, true),\n"
            " b.wheelDelta({deltaY: 0, deltaX: -3}, false),\n"
            " b.wheelDelta({deltaY: 5, deltaX: 0}, false)]")
        self.assertEqual(got, [-3, 0, 5])

    def test_every_mode_says_what_it_is(self):
        for mode, word in (("frame", "holds still"), ("fit", "changes as you pan"),
                           ("robust", "nothing in this frame")):
            text = self.js(
                "b.scaleCaption({mode: %s, scale: 'symlog', knee: 0.7, top: 4,"
                " base: 4, peak: 4, zoom: 1, clipped: 0, outlier: false})"
                % json.dumps(mode))
            self.assertIn(word, text, mode)
            self.assertIn("Symlog", text, mode)


class TestTheLogLogSpectrumReadsFlatAsFlat(unittest.TestCase):
    """The log-log view's slope, against counting that nothing disturbs."""

    @classmethod
    def setUpClass(cls):
        cls.NODE = node()
        if cls.NODE is None:
            raise unittest.SkipTest("no node to run the javascript against")

    def slopes(self, frames):
        out = subprocess.run(
            [self.NODE, "-e",
             "var b = require(%s);\n"
             "console.log(JSON.stringify(%s.map(function (c) {\n"
             "  var s = b.spectrumOf(c), f = b.logSlope(s), a = b.specLogAxes(s);\n"
             "  var some = s.relative.filter(function (v) { return v > 0; });\n"
             "  return {fit: f, axes: a, loudest: s.loudest[0], chance: s.chanceMax,\n"
             "          least: Math.min.apply(null, some),\n"
             "          words: b.slopeCaption(f)}; })));"
             % (json.dumps(BROWSER), json.dumps(frames))],
            capture_output=True, text=True, timeout=300)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        return json.loads(out.stdout.strip())

    def test_flat_counting_is_called_flat(self):
        """And the widened error is wide enough: SLOPE_SCATTER, measured."""
        frames = []
        for seed in range(60):
            rng = random.Random(seed)
            frames.append([poisson(rng, 0.7) for _ in range(1200)])
        got = self.slopes(frames)
        slopes = [g["fit"]["slope"] for g in got]
        mean = sum(slopes) / len(slopes)
        sd = math.sqrt(sum((s - mean) ** 2 for s in slopes) / (len(slopes) - 1))
        se = sum(g["fit"]["se"] for g in got) / len(got)
        self.assertLess(abs(mean), 3 * sd / math.sqrt(len(slopes)),
                        "the slope of nothing is not centred on nought")
        self.assertGreaterEqual(se, 0.9 * sd,
                                "the widened error understates the slope's scatter "
                                "(%.3f against %.3f)" % (se, sd))
        called = sum(1 for g in got if "level within" not in g["words"])
        self.assertLessEqual(called, 2, "%d of 60 healthy frames called sloped" % called)

    def test_one_enormous_second_is_not_called_a_slope(self):
        """A burst's spectrum is flat to the last decimal, and so is its fit.

        The slope then comes out at a few thousandths with an error smaller
        still -- clear of its scatter, and meaningless -- which the floor is
        there to catch. November's 9507 in a frame of ones, as the case.
        """
        rng = random.Random(3)
        counts = [poisson(rng, 0.7) for _ in range(1200)]
        counts[700] = 9507
        got, = self.slopes([counts])
        self.assertIn("level within", got["words"])
        self.assertNotIn("-0.00", got["words"])

    def test_a_wandering_rate_tilts_the_line(self):
        rng = random.Random(5)
        lam, counts = 4.0, []
        for _ in range(3600):
            lam = min(12.0, max(0.5, lam + rng.gauss(0, 0.12)))
            counts.append(poisson(rng, lam))
        got, = self.slopes([counts])
        self.assertGreater(got["fit"]["slope"], 0)
        self.assertIn("rising toward the long periods", got["words"])

    def test_the_axes_hold_everything_drawn_against_them(self):
        rng = random.Random(9)
        got, = self.slopes([[poisson(rng, 2.0) for _ in range(1200)]])
        lo, hi = got["axes"]["lo"], got["axes"]["hi"]
        for name in ("loudest", "chance", "least"):
            self.assertLessEqual(lo, got[name], name)
            self.assertGreaterEqual(hi, got[name], name)
        self.assertLessEqual(lo, 1)
        self.assertGreaterEqual(hi, 1, "flat is off the chart")
        for edge in (lo, hi):
            self.assertAlmostEqual(math.log10(edge), round(math.log10(edge)),
                                   msg="%s is not a decade" % edge)


class TestEveryControlDrawsAChart(unittest.TestCase):
    """The inspector, through a stub page: every chip, the wheel, the reset.

    The functions above decide what the chart shows; this is the wiring --
    a control that throws only when somebody clicks it. See the head of
    tests/browser_stub.js.
    """

    @classmethod
    def setUpClass(cls):
        cls.NODE = node()
        if cls.NODE is None:
            raise unittest.SkipTest("no node to run the javascript against")
        out = subprocess.run(
            [cls.NODE, os.path.join(ROOT, "tests", "browser_stub.js"), BROWSER],
            capture_output=True, text=True, timeout=120)
        if out.returncode != 0:
            raise AssertionError(out.stdout + out.stderr)
        cls.report = json.loads(out.stdout.strip().splitlines()[-1])

    def test_nothing_threw(self):
        self.assertEqual(self.report["errors"], [])
        self.assertTrue(self.report["opened"], "the frame never opened")

    def test_the_chart_states_its_scale_in_every_mode(self):
        drawn = self.report["drawn"]
        self.assertEqual(len(drawn), 6)
        for d in drawn:
            self.assertEqual(d["corner"], "%s · %s" % (d["mode"], d["scale"]))
            self.assertIn("Scale: %s" % d["mode"], d["caption"])

    def test_the_burst_is_named_and_not_lost(self):
        """Robust draws November's 9507 clipped, with its count beside it."""
        self.assertGreater(self.report["carets"], 0)
        robust = [d for d in self.report["drawn"] if d["mode"] == "robust"]
        for d in robust:
            self.assertIn("9507", d["caption"])
            self.assertIn("clipped", d["caption"])

    def test_shift_zooms_counts_and_a_double_click_undoes_it(self):
        self.assertIn("×", self.report["zoomed"]["corner"])
        self.assertIn("zoomed", self.report["zoomed"]["caption"])
        self.assertNotIn("×", self.report["reset"]["corner"])
        self.assertNotIn("zoomed", self.report["reset"]["caption"])

    def test_the_spectrum_draws_on_both_axes(self):
        self.assertTrue(self.report["linear"])
        self.assertIn("Fitted slope", self.report["loglog"]["caption"])
        self.assertTrue(self.report["loglog"]["slope"])
