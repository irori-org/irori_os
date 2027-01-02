# Energy

A dashboard for solar, battery, grid, car and appliances. It has no program: only a page, and
settings that Irori checks. What it shows and how the numbers are worked out is in
[docs/specs/energy.md](../../docs/specs/energy.md).

- `config.schema.json`: the settings, where the owner chooses sensors and enters prices.
- `dashboard/calc.js`: the calculation. It uses nothing of the browser, so it can be tested alone.
- `dashboard/energy.js`, `energy.css`, `index.html`: the page. Plain JavaScript, no build step.

```bash
node --test extensions/energy/tests/calc.test.mjs
```
