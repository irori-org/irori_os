// What the Files page works out by itself. Run with
// `node --test extensions/files/tests/logic.test.mjs`.

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

// The page's scripts are modules named `.js`, which not every Node takes for one.
const source = await readFile(new URL("../app/logic.js", import.meta.url), "utf8");
const logic = await import(`data:text/javascript,${encodeURIComponent(source)}`);

test("paths are taken apart and put together", () => {
  assert.equal(logic.parentOf("a/b/c.txt"), "a/b");
  assert.equal(logic.parentOf("c.txt"), "");
  assert.equal(logic.nameOf("a/b/c.txt"), "c.txt");
  assert.equal(logic.join("", "c.txt"), "c.txt");
  assert.deepEqual(logic.foldersTo("a/b/c.txt"), ["a", "a/b"]);
  assert.deepEqual(logic.foldersTo("c.txt"), []);
  assert.deepEqual(logic.foldersTo(""), []);
});

test("a path survives the address bar", () => {
  for (const path of ["", "a/b c.txt", "a/100%.txt", "a/ü#?.txt"]) {
    assert.equal(logic.fromAddress(logic.toAddress(path)), path);
  }
  assert.equal(logic.fromAddress("a/100%.txt"), "a/100%.txt");
  assert.equal(logic.fromAddress("flows/"), "flows");
});

test("an error names its line, which is then found", () => {
  assert.equal(logic.lineIn("line 12: this is not valid TOML: x"), 12);
  assert.equal(logic.lineIn("the disk is full"), null);
  assert.equal(logic.plain("changed: this file was changed"), "This file was changed");
  const text = "one\ntwo\nthree";
  assert.equal(text.slice(...logic.rangeOfLine(text, 2)), "two");
  assert.equal(text.slice(...logic.rangeOfLine(text, 99)), "three");
});

test("only a file whose every line ends like Windows does is saved that way", () => {
  assert.equal(logic.endsLikeWindows("a\r\nb\r\n"), true);
  assert.equal(logic.endsLikeWindows("a\r\nb\n"), false);
  assert.equal(logic.endsLikeWindows("\n\r\n"), false);
  assert.equal(logic.endsLikeWindows("a"), false);
});

test("sizes and reasons are in words", () => {
  assert.equal(logic.sizeInWords(12), "12 bytes");
  assert.equal(logic.sizeInWords(2048), "2 KB");
  assert.equal(logic.sizeInWords(3 * 1024 * 1024), "3.0 MB");
  assert.equal(logic.whyViewOnly("areas.toml", "edit"), null);
  assert.match(logic.whyViewOnly("dashboards/hall/index.html", "view"), /Dashboards/);
  assert.match(logic.whyViewOnly("users.toml", "view"), /who can reach/);
});

test("deleting a flow file says what else stops", () => {
  assert.match(logic.beforeDeleting("flows/My flow.json", false), /it stops\. You can restore/);
  assert.equal(logic.beforeDeleting("flows/a.md", false), "You can restore it from Deleted files.");
  assert.match(logic.beforeDeleting("flows", true), /empty folder/);
});
