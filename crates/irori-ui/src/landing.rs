//! Where a vendor's sign-in page sends the person back to: `/irori/{extension}` on this Irori's
//! own address. The page hands its address to the action that waits for it (a field with
//! `landing` in the manifest), so nobody copies it, and then goes back to the setup.
//!
//! It is a page like any other: the action needs an owner who is signed in to Irori, and the
//! extension checks that the address answers the sign-in it asked for.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_navigate, use_params_map};

use crate::api::{self, Extension};

/// The action, its way and the field that take the address, when the extension waits for one.
fn waits(extension: &Extension) -> Option<(String, String, String)> {
    extension
        .actions
        .iter()
        .filter(|action| extension.available_actions.contains(&action.id))
        .find_map(|action| {
            action.ways.iter().find_map(|way| {
                let field = way.fields.iter().find(|field| field.landing)?;
                Some((action.id.clone(), way.id.clone(), field.id.clone()))
            })
        })
}

/// This page's full address, taken out of the address bar and the browser's history: it holds a
/// code that signs in to the vendor's account.
fn take_address() -> String {
    let location = window().location();
    let address = location.href().unwrap_or_default();
    if let (Ok(path), Ok(history)) = (location.pathname(), window().history()) {
        let _ =
            history.replace_state_with_url(&web_sys::wasm_bindgen::JsValue::NULL, "", Some(&path));
    }
    address
}

#[component]
pub fn Landing() -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let crate::Session(session) = expect_context::<crate::Session>();
    let id = use_params_map().with_untracked(|params| params.get("id").unwrap_or_default());
    let navigate = use_navigate();
    let address = take_address();
    let came_back = address.contains('?');
    let sent = StoredValue::new(false);
    let trouble = RwSignal::new(None::<String>);
    let setup = format!("/extensions?settings={id}");
    // Once the home is there: at the public address, the person may have to sign in to Irori first.
    Effect::new({
        let setup = setup.clone();
        move |_| {
            let extension = live.home.with(|home| {
                home.extensions
                    .iter()
                    .find(|(known, _)| known.as_str() == id)
                    .map(|(known, extension)| (known.clone(), waits(extension)))
            });
            let Some((extension, waits)) = extension.filter(|_| !sent.get_value()) else {
                return;
            };
            sent.set_value(true);
            let Some((action, way, field)) = waits.filter(|_| came_back) else {
                trouble.set(Some("Irori does not wait for a sign-in here.".to_owned()));
                return;
            };
            let request = api::ActionRequest {
                way,
                fields: [(field, address.clone())].into(),
                settings: serde_json::Map::new(),
            };
            let navigate = navigate.clone();
            let setup = setup.clone();
            spawn_local(async move {
                match api::trigger_action_with(&extension, &action, &request).await {
                    Ok(_) => {
                        crate::refresh(live);
                        navigate(
                            &setup,
                            leptos_router::NavigateOptions {
                                replace: true,
                                ..Default::default()
                            },
                        );
                    }
                    Err(why) => {
                        let _ = trouble.try_set(Some(why));
                    }
                }
            });
        }
    });
    let not_theirs = move || session.with(|s| s.as_ref().is_some_and(api::Session::limited));
    view! {
        <section class="card">
            <h1>"Finish signing in"</h1>
            {move || if not_theirs() {
                view! { <p class="why">"Only an owner of the home can finish this sign-in."</p> }
                    .into_any()
            } else if let Some(why) = trouble.get() {
                view! {
                    <p class="why" role="alert">{why}</p>
                    <p>
                        <leptos_router::components::A href=setup.clone() attr:class="quiet-button">
                            "Back to the setup"
                        </leptos_router::components::A>
                    </p>
                }
                    .into_any()
            } else {
                view! {
                    <p class="setup-wait" role="status">
                        <span class="join-wait" aria-hidden="true"></span>
                        "Irori finishes the sign-in."
                    </p>
                }
                    .into_any()
            }}
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_action_that_is_offered_and_takes_an_address_gets_it() {
        let extension = |available: &[&str], landing: bool| -> Extension {
            serde_json::from_value(serde_json::json!({
                "name": "Car",
                "state": "running",
                "available_actions": available,
                "actions": [{ "id": "join", "label": "Join" }, {
                    "id": "sign_in", "label": "Sign in", "place": "setup",
                    "ways": [{ "id": "landed", "label": "I signed in", "fields": [
                        { "id": "address", "label": "Address", "landing": landing }
                    ] }],
                }],
            }))
            .expect("an extension")
        };
        let found = waits(&extension(&["join", "sign_in"], true));
        let expected = ("sign_in", "landed", "address");
        assert_eq!(
            found.as_ref().map(|(a, w, f)| (&**a, &**w, &**f)),
            Some(expected)
        );
        assert_eq!(
            waits(&extension(&["join"], true)),
            None,
            "signed in already"
        );
        assert_eq!(waits(&extension(&["sign_in"], false)), None);
    }
}
