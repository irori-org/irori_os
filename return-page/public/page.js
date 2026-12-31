import { extensionOf, homeOf, landing, typedHome } from "./home.js";

const at = (id) => document.getElementById(id);
const { search } = location;
const extension = extensionOf(location.pathname);

if (extension && search) {
  const home = homeOf(new URLSearchParams(search).get("state"));
  if (home) {
    at("text").textContent = "Go back to finish the sign-in. Continue only if this is your Irori:";
    at("home").textContent = home;
    at("go").href = landing(home, extension, search);
    at("known").hidden = false;
    at("change").addEventListener("click", () => edit(home));
  } else {
    edit("");
  }
}

/** Asks for the address, with the one that is known filled in. */
function edit(home) {
  at("text").textContent = "Go back to finish the sign-in. Enter the address that you use to open Irori.";
  at("known").hidden = true;
  at("edit").hidden = false;
  at("address").value = home;
  at("address").focus();
  at("address").select();
}

at("edit").addEventListener("submit", (event) => {
  event.preventDefault();
  const home = typedHome(at("address").value);
  if (home) {
    location.assign(landing(home, extension, search));
  } else {
    at("wrong").textContent = "This is not an address. Example: http://192.168.1.20:8480";
  }
});
