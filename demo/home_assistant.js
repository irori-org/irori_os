// "Try Irori": the automations of the pretend Home Assistant, which a visitor can bring over to
// Irori as flows. In Irori the Automations extension asks the Home Assistant extension for them
// (`extensions/protocols/homeassistant/src/automations.rs` and `twins.rs`). Here this script
// answers, with what those would.
//
// `fake.js` uses this.
const demoHomeAssistant = (home) => {
  "use strict";

  const PENDANT = { entity_id: "light.pendant" };
  const AUTOMATIONS = [
    {
      entity_id: "automation.dinner_light",
      id: "1700000000001",
      on: true,
      acts_on: ["e-pendant"],
      setup: {
        alias: "Dinner light",
        description: "",
        triggers: [{ trigger: "time", at: "18:30:00" }],
        conditions: [{ condition: "state", entity_id: "light.pendant", state: "off" }],
        actions: [{ action: "light.turn_on", target: PENDANT, data: { brightness_pct: 70 } }],
        mode: "single",
      },
    },
    {
      entity_id: "automation.dining_room_off_at_night",
      id: "1700000000002",
      on: true,
      acts_on: ["e-pendant"],
      setup: {
        alias: "Dining room off at night",
        description: "",
        triggers: [{ trigger: "time", at: "23:30:00" }],
        conditions: [],
        actions: [{ action: "light.turn_off", target: PENDANT }],
        mode: "single",
      },
    },
    {
      entity_id: "automation.garden_off_at_midnight",
      id: "1700000000003",
      on: false,
      acts_on: [],
      setup: {
        alias: "Garden off at midnight",
        description: "",
        triggers: [{ trigger: "time", at: "00:00:00" }],
        conditions: [],
        // A whole area, which a flow can't act on: the page says so.
        actions: [{ action: "light.turn_off", target: { area_id: "garden" } }],
        mode: "single",
      },
    },
  ];
  const SCRIPTS = [
    {
      entity_id: "script.blink_dining_room",
      id: "blink_dining_room",
      on: false,
      setup: {
        alias: "Blink the dining room light",
        sequence: [
          { action: "light.turn_off", target: PENDANT },
          { delay: 1 },
          { action: "light.turn_on", target: PENDANT },
        ],
      },
    },
  ];

  /** The automations Irori switched off, as the extension keeps them. */
  let held = [];
  const byName = (all) => all
    .map(({ entity_id, id, on, setup }) => ({ entity_id, name: setup.alias, on, id }))
    .sort((a, b) => (a.name.toLowerCase() < b.name.toLowerCase() ? -1 : 1));
  const named = ({ entity_id: id }) => AUTOMATIONS.find(({ entity_id }) => entity_id === id);
  const setup = (all, { id }, what) => {
    const found = all.find((one) => one.id === id);
    if (!found) throw new Error(`Home Assistant keeps no setup for this ${what} that can be read`);
    return found.setup;
  };

  const ANSWERS = {
    "automations.list": () => ({
      automations: byName(AUTOMATIONS),
      scripts: byName(SCRIPTS),
      // The pretend Home Assistant's entities have the ids there that they were given here.
      entities: Object.fromEntries(home().entities.filter(({ protocol }) => protocol === "homeassistant")
        .map(({ id, unique_id }) => [id, unique_id])),
    }),
    "automation.setup": (params) => setup(AUTOMATIONS, params, "automation"),
    "script.setup": (params) => setup(SCRIPTS, params, "script"),
    "automations.acting": () => ({
      automations: AUTOMATIONS.filter(({ on, acts_on }) => on && acts_on.length)
        .map(({ entity_id, acts_on, setup: { alias } }) => ({ entity_id, name: alias, acts_on })),
    }),
    "twins.list": () => ({ twins: held }),
    "twin.hand_over"(params) {
      const automation = named(params);
      if (!automation) {
        throw new Error(`Home Assistant has no automation \`${params.entity_id}\`; nothing was switched off`);
      }
      const { entity_id, on, setup: { alias } } = automation;
      const ours = held.some((one) => one.entity_id === entity_id);
      if (!on) return { switched_off: ours, already_off: !ours };
      automation.on = false;
      if (!ours) held.push({ entity_id, name: alias });
      return { switched_off: true };
    },
    "twin.give_back"(params) {
      if (!held.some(({ entity_id }) => entity_id === params.entity_id)) return { switched_on: false };
      held = held.filter(({ entity_id }) => entity_id !== params.entity_id);
      named(params).on = true;
      return { switched_on: true };
    },
    "twin.forget"(params) {
      held = held.filter(({ entity_id }) => entity_id !== params.entity_id);
      return {};
    },
  };

  /** Answers the Automations extension. Throws what is wrong. */
  return (method, params) => {
    if (!Object.hasOwn(ANSWERS, method)) throw new Error(`this extension does not answer \`${method}\``);
    // A copy: what is asked for and changed there isn't changed here.
    return structuredClone(ANSWERS[method](params));
  };
};
