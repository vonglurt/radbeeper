/* SPDX-License-Identifier: MIT
 * Copyright (c) 2026 Paul Richeson
 *
 * src/browser.js's inspector, driven through a stub page under node: every
 * scale mode, both count scales, both spectrum axes, the wheel with and
 * without shift, a drag and a double-click -- and a JSON report of what was
 * drawn and whether anything threw.
 *
 * WHY A STUB AND NOT A BROWSER. The arithmetic behind the chart is pinned by
 * tests/test_browser_js.py one function at a time; what that cannot see is
 * the wiring -- a chip that calls a function that is not there, a handler
 * left pointing at the old signature -- which throws only when somebody
 * clicks. Node has no canvas and no DOM, so this gives it the dozen methods
 * the inspector actually calls, records what is written on the canvas, and
 * clicks everything. It is not a picture of the chart; it is proof that
 * every control draws one.
 *
 * Usage: node tests/browser_stub.js src/browser.js
 */
"use strict";
var path = require("path").resolve(process.argv[2]);

// ------------------------------------------------------------ the frame ---
// One RBF1 frame of 1200 seconds: ones and twos, a step up halfway, and one
// burst of 9507 -- November's, in a frame of its own.
var bytes = [0x52, 0x42, 0x46, 0x31, 0];
function varint(v) {
  do {
    var b = v & 0x7f;
    v = Math.floor(v / 128);
    bytes.push(v ? b | 0x80 : b);
  } while (v);
}
varint(7);
varint(1795000000);
varint(1200);
var seed = 3;
for (var i = 0; i < 1200; i++) {
  seed = (seed * 1103515245 + 12345) % 2147483648;
  if (i === 700) {
    bytes.push(0xfe);
    varint(1);
    varint(9507);
  } else {
    bytes.push((seed >> 16) % 3 + (i > 600 ? 1 : 0));
  }
}
varint(0);
var frame = new Uint8Array(bytes);

var helpers = require(path);
var rows = helpers.readFrames(frame).map(helpers.summarise);
var month = rows[0].month, seq = rows[0].seq;
delete require.cache[require.resolve(path)];

// ------------------------------------------------------------- the page ---
var texts = [], errors = [];
function Ctx() {}
["setTransform", "clearRect", "fillRect", "beginPath", "moveTo", "lineTo",
 "closePath", "fill", "stroke", "arc", "setLineDash"].forEach(function (m) {
  Ctx.prototype[m] = function () {};
});
Ctx.prototype.fillText = function (t) { texts.push(String(t)); };
Ctx.prototype.measureText = function (t) { return { width: String(t).length * 6 }; };

function Node(tag) {
  this.tag = tag;
  this.children = [];
  this.className = "";
  this.style = {};
  this.textContent = "";
  this.title = "";
  this.clientWidth = 700;
}
Node.prototype.appendChild = function (c) { this.children.push(c); return c; };
Node.prototype.removeChild = function (c) {
  this.children.splice(this.children.indexOf(c), 1);
};
Object.defineProperty(Node.prototype, "firstChild", {
  get: function () { return this.children[0] || null; }
});
Node.prototype.querySelector = function (sel) {
  var cls = sel.replace(/^\./, ""), found = null;
  (function walk(n) {
    if (found) return;
    if ((" " + n.className + " ").indexOf(" " + cls + " ") >= 0) found = n;
    n.children.forEach(walk);
  })(this);
  return found;
};
Node.prototype.getContext = function () { return new Ctx(); };
Node.prototype.setPointerCapture = function () {};

var host = new Node("div");
var payloads = {
  "rb-manifest": JSON.stringify({ months: [{ label: month, frames: 1,
    bytes: frame.length, embedded: true, file: "frames.bin" }] }),
  "rb-frames": Buffer.from(frame).toString("base64")
};
global.document = {
  readyState: "complete",
  body: {},
  createElement: function (t) { return new Node(t); },
  getElementById: function (id) {
    if (id === "rb-browser") return host;
    if (payloads[id] === undefined) return null;
    var n = new Node("script");
    n.textContent = payloads[id];
    return n;
  }
};
global.window = { devicePixelRatio: 2 };
global.getComputedStyle = function () {
  return { getPropertyValue: function () { return ""; } };
};
global.location = { hash: "#" + month + "/" + seq };
global.history = { replaceState: function () {} };
process.on("uncaughtException", function (e) { errors.push(String(e.stack || e)); });

function all(n, out) {
  out = out || [];
  out.push(n);
  n.children.forEach(function (c) { all(c, out); });
  return out;
}
function button(cls, text) {
  return all(host).filter(function (n) {
    return n.tag === "button" && n.className.split(" ").indexOf(cls) >= 0
      && n.textContent === text;
  })[0];
}
function canvas() { return all(host).filter(function (n) { return n.tag === "canvas"; })[0]; }
function caption() {
  var c = all(host).filter(function (n) { return n.className.indexOf("rb-caption") >= 0; })[0];
  return c ? c.textContent : "";
}
function corner() {
  return texts.filter(function (t) { return t.indexOf(" · ") > 0; }).slice(-1)[0];
}
function settle() { return new Promise(function (r) { setTimeout(r, 5); }); }
function click(cls, text) {
  var b = button(cls, text);
  if (!b) throw new Error("no " + cls + " button " + JSON.stringify(text));
  b.onclick();
}
function wheel(shift, dy, dx) {
  canvas().onwheel({ preventDefault: function () {}, shiftKey: shift,
                     deltaY: dy, deltaX: dx, offsetX: 350 });
}

require(path);

(async function () {
  var report = { drawn: [] };
  try {
    await settle();
    report.opened = !!canvas();
    ["frame", "robust", "fit"].forEach(function (mode) {
      ["lin", "symlog"].forEach(function (scale) {
        click("rb-scale", mode);
        click("rb-scale", scale);
        report.drawn.push({ mode: mode, scale: scale, corner: corner(),
                            caption: caption() });
      });
    });
    click("rb-scale", "robust");
    report.carets = texts.filter(function (t) { return t === "9507"; }).length;
    wheel(true, 0, -3);   // shift on a Mac: the turn arrives as deltaX
    wheel(true, -3, 0);
    report.zoomed = { corner: corner(), caption: caption() };
    wheel(false, -3, 0);
    wheel(false, 0, 5);   // a sideways swipe: not a zoom
    canvas().onpointerdown({ offsetX: 100, pointerId: 1 });
    canvas().onpointermove({ offsetX: 160 });
    canvas().onpointerup();
    canvas().ondblclick();
    report.reset = { corner: corner(), caption: caption() };
    click("rb-tab", "spectrum");
    await settle();
    report.linear = caption();
    click("rb-scale", "log-log");
    report.loglog = { caption: caption(),
                      slope: texts.filter(function (t) { return /^slope /.test(t); }).slice(-1)[0] };
  } catch (e) {
    errors.push(String(e.stack || e));
  }
  report.errors = errors;
  console.log(JSON.stringify(report));
})();
