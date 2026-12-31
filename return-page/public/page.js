import { target } from "./home.js";

const at = (id) => document.getElementById(id);
const back = target(location.pathname, location.search);

if (back) {
  at("text").textContent = "Your sign-in is ready. Continue only if this is your Irori:";
  at("home").textContent = back.home;
  at("home").hidden = false;
  at("go").href = back.url;
  at("go").hidden = false;
} else if (location.search) {
  at("text").textContent =
    "This page does not know the address of your Irori. Copy the address of this page and paste it in Irori.";
  at("copy").hidden = false;
  at("copy").addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(location.href);
      at("note").textContent = "Copied. Paste it in Irori.";
    } catch {
      at("note").textContent = "The browser blocked the copy. Copy the address from the address bar.";
    }
  });
}
