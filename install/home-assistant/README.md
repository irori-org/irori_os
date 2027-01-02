# Irori as a Home Assistant app (staged)

This folder is the Home Assistant app definition. It is kept here so it changes with the image,
but Home Assistant installs it from a small repository of its own, the one people add to
Home Assistant's app store. This repository isn't that one.

## Setting up the app repository (once, by the owner)

1. Create a public repository, for example `irori-home-assistant`.
2. Copy `repository.yaml` to its root, with `url` pointing at the new repository, and the
   `irori/` folder beside it:

   ```
   repository.yaml
   irori/
     config.yaml
     DOCS.md
   ```

   In the copy, set `version` in `irori/config.yaml` to the newest release, such as `1.10.0`.
   Here it is a placeholder, `0.0.0`, which no image has.

3. Check that the image can be pulled without signing in. The `irori` package under the
   `irori-org` organization on ghcr.io is already public. Home Assistant can't pull a private
   image.
4. In Home Assistant: Settings → Apps → Install app, then the top-right menu → Repositories,
   and add the new repository's URL.

## On every release

The release workflow publishes `ghcr.io/irori-org/irori:<version>`. The first version at this
address is `1.9.1`. **After** the workflow has published a version, set `version` in the app
repository's `irori/config.yaml` to that version and push. Home Assistant then offers the
update. If you change it before the image exists, users are offered an update that can't be
downloaded.

This step is done by hand: the release workflow can't write to another repository.

## Not yet

- An `icon.png` and `logo.png` (Home Assistant shows a placeholder until they're added).
- Using Home Assistant's app token (`SUPERVISOR_TOKEN`), so nothing has to be pasted.
- Ingress (Irori in Home Assistant's sidebar).
