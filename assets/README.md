# IroriOS brand assets

Two marks: **A** (sunken hearth) and **B** (geometric flame). All SVG, no raster needed.

**Mark A is the one in use**: README banner, web UI favicon and header, and the `irori serve`
terminal banner. B is kept as the alternative. Switching:

- `README.md`: point the banner at `irori-banner-b.svg` and `irori-banner-b-dark.svg`.
- `crates/irori/assets/`: replace `favicon.svg` with a copy of `favicon-b.svg`, and in
  `index.html` replace the inline mark A `<svg>` with mark B's geometry.
- `crates/irori/src/banner.rs`: the terminal art is hand-drawn in code, based on
  `irori-cli-art.txt` (a design reference, not read at runtime). That file only has mark A's
  square hearth, so mark B needs new terminal art designed first, then copied into `banner.rs`.

Naming: **IroriOS** is the brand (logo, wordmark); **Irori** / `irori` is the program.

| File | Use |
| --- | --- |
| `irori-mark-{a,b}.svg` | the mark alone, 48×48, transparent |
| `irori-mark-{a,b}-mono.svg` | one-colour, uses `currentColor` |
| `irori-mark-{a,b}-knockout.svg` | for dark backgrounds |
| `favicon-{a,b}.svg` | favicon (32px intrinsic, scales) |
| `irori-avatar-{a,b}.svg` + `-dark` | GitHub org/repo avatar, 512×512 |
| `irori-lockup-{a,b}.svg` + `-dark` | horizontal mark + wordmark |
| `irori-stacked-{a,b}.svg` | stacked lockup |
| `irori-banner-{a,b}.svg` + `-dark` | README header, 1280×320 |
| `irori-og-{a,b}.svg` | social / OG card, 1200×630 |
| `try-irori.svg` | the button in `README.md` that opens the browser demo, on light and dark |
| `irori-cli-art.txt` | terminal banner design (copied by hand into `crates/irori/src/banner.rs`) |

Tokens: ink `#1c1714` · paper `#faf7f4` · ember `#c4552b` · muted `#9a8f86`.
Type: IBM Plex Sans (wordmark, 500) and IBM Plex Mono (labels).

## README header

```md
<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/irori-banner-a-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/irori-banner-a.svg">
    <img src="assets/irori-banner-a.svg" alt="IroriOS" width="640">
  </picture>
</h1>
```

## Favicon

The web UI embeds a copy of `favicon-a.svg` as `crates/irori/assets/favicon.svg`, served at
`/favicon.svg`:

```html
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
```

## Home screen icons

A phone that adds Irori to its home screen reads `crates/irori/assets/manifest.webmanifest` and
these images, all drawn from `irori-avatar-a.svg`. Its background is opaque and the mark stands
clear of the edges, so a phone can cut the icon to its own shape.

| File in `crates/irori/assets/` | Size | Read by |
| --- | --- | --- |
| `icon-192.png` | 192×192 | the manifest (Android, desktop browsers) |
| `icon-512.png` | 512×512 | the manifest (Android's splash screen) |
| `apple-touch-icon.png` | 180×180 | iPhone and iPad |

To make them again on a Mac, for each size:

```sh
sips -s format png -z 512 512 assets/irori-avatar-a.svg --out crates/irori/assets/icon-512.png
```

## Notes

- Lockups and banners use `<text>`; install IBM Plex or convert text to outlines if you need byte-identical rendering everywhere. The marks themselves are pure geometry and render identically anywhere.
- Clear space around the mark: one stroke-width (1/12 of the mark's height) on all sides.
- Minimum mark size: 16px. Below that, drop the wordmark.
