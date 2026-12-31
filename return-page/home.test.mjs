import assert from "node:assert/strict";
import { test } from "node:test";
import { extensionOf, homeOf, landing, typedHome } from "./public/home.js";

const hex = (text) => Buffer.from(text).toString("hex");
const state = (home) => `0123abcd.${hex(home)}`;

test("the address of the home comes back from the state", () => {
  for (const home of [
    "http://localhost:8480",
    "http://irori.local:8480",
    "http://192.168.1.20:8480",
    "http://[fd00::1]:8480",
    "https://home.example.com",
  ]) {
    assert.equal(homeOf(state(home)), home);
  }
});

test("only a plain web address is a home", () => {
  for (const other of [
    "javascript:alert(1)",
    "data:text/html,hello",
    "ftp://example.com",
    "https://home.example.com/",
    "https://home.example.com/path",
    "https://home.example.com?x=1",
    "https://me@home.example.com",
    "https://home.example.com:443",
    "//home.example.com",
    "home.example.com",
  ]) {
    assert.equal(homeOf(state(other)), null, other);
  }
  for (const broken of [null, "", "0123abcd", ".", "0123abcd.zz", `${state("https://a.example")}0`]) {
    assert.equal(homeOf(broken), null, String(broken));
  }
});

test("a typed address is read as a person means it", () => {
  for (const [typed, home] of [
    [" http://192.168.1.20:8480 ", "http://192.168.1.20:8480"],
    ["192.168.1.20:8480", "http://192.168.1.20:8480"],
    ["irori.local:8480", "http://irori.local:8480"],
    ["localhost:8480/extensions?settings=tesla", "http://localhost:8480"],
    ["https://Home.Example.com/", "https://home.example.com"],
  ]) {
    assert.equal(typedHome(typed), home, typed);
  }
  for (const wrong of ["", "  ", "my irori", "javascript:alert(1)", "ftp://a.example", "file:///etc", "http://a@b.example"]) {
    assert.equal(typedHome(wrong), null, wrong);
  }
});

test("the person goes to the landing page of the same extension, with all the service said", () => {
  assert.equal(extensionOf("/irori/tesla"), "tesla");
  assert.equal(extensionOf("/irori/tesla/"), "tesla");
  for (const path of ["/", "/irori/", "/irori/../x", "/irori/a/b", "//evil.example", "/other/tesla"]) {
    assert.equal(extensionOf(path), null, path);
  }
  const said = "?code=NA_a%2Bb&state=x.y&issuer=x";
  assert.equal(landing("http://localhost:8480", "tesla", said), `http://localhost:8480/irori/tesla${said}`);
});
