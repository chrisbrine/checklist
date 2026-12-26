/* What the Needs You page leaves out of the texts of agents, and what it must never touch. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {cleaned, commandWords, plain} from "./needs-you-text.js";

const marks = ["\u061c", "\u200e", "\u200f", "\u202a", "\u202b", "\u202c", "\u202d", "\u202e", "\u2066", "\u2067", "\u2068", "\u2069"];

test("every mark that turns a text around goes, and letters of any script stay", () => {
  for (const mark of marks) assert.equal(plain(`a${mark}b`), "ab", mark.codePointAt(0).toString(16));
  for (const text of ["\u05e9\u05dc\u05d5\u05dd 12", "\u0645\u0631\u062d\u0628\u0627\u060c \u0661", "\u06cc\u200c\u06a9", "\ud83d\udc69\u200d\ud83d\ude80", "a\n\tb"]) assert.equal(plain(text), text);
  assert.equal(plain(null), "");
});

test("a reply loses the marks in its texts, and what names something to the service stays exactly as it is", () => {
  const told = {id: "r\u202e", project_id: "p\u202e", title: "t\u202e", form_identity: "f\u202e", answer_total: "2", protected: true, target: null, fields: [{id: "q\u202e", label: "l\u202e", options: [{id: "o\u202e", label: "w\u202e"}]}],
    answers: [{values: [{field_id: "q\u202e", choice_ids: ["o\u202e"], text: "x\u202e"}]}], next_cursor: "c\u202e", files: [{sha256: "s\u202e", name: "n\u202e"}], command: {text: "make\u202e", reason: "y\u202e"}};
  assert.deepEqual(cleaned(told), {...told, title: "t", fields: [{id: "q\u202e", label: "l", options: [{id: "o\u202e", label: "w"}]}], answers: [{values: [{field_id: "q\u202e", choice_ids: ["o\u202e"], text: "x"}]}], files: [{sha256: "s\u202e", name: "n"}], command: {text: "make\u202e", reason: "y"}});
});

test("a command stands without anything unseen, and says when something was left out", () => {
  assert.deepEqual(commandWords({text: "make check\n\t--all"}), {shown: "make check\n\t--all", isShortened: false});
  for (const unseen of [...marks, "\u200b", "\u200d", "\u2060", "\ufeff", "\u00ad", "\u0000", "\u001b", "\u0085"]) assert.deepEqual(commandWords({text: `rm${unseen} x`}), {shown: "rm x", isShortened: true}, unseen.codePointAt(0).toString(16));
  assert.deepEqual(commandWords({text: "a\r\nb"}), {shown: "a\nb", isShortened: true});
});
