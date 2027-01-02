// Types for irori.js, bridge version 1. Specification: docs/specs/dashboards.md.

/** `<kind>.<object_id>`, such as `light.living_room_lamp`. */
export type EntityId = string;

export interface Theme {
  /** Whether the dashboard is drawn dark. Fixed by the dashboard, or following the device. */
  dark: boolean;
  /** The device or Irori's settings ask for less motion. */
  reduced_motion: boolean;
  /** Irori's CSS custom properties for this theme: `--bg`, `--fg`, `--card`, `--ember`, … */
  tokens: Record<string, string>;
}

export interface Hello {
  bridge: 1;
  dashboard: { id: string; name: string };
  theme: Theme;
  /**
   * The patterns from dashboard.toml, and whether this person may ask to change it. `settings`:
   * whether they may change the settings of the extension it comes with.
   */
  can: { entities: string[]; control: string[]; ask: boolean; settings: boolean };
}

export interface Entity {
  /** The kind is the part before the dot: `light`, `sensor`, `cover`, … */
  id: EntityId;
  name: string;
  device_id?: string;
  /** Overrides the device's area. The entity's area is `area_id ?? device.area_id`. */
  area_id?: string;
  /** What the entity can do, tagged by kind: `{ kind: "light", brightness: true }`. */
  capabilities: { kind: string } & Record<string, unknown>;
  /** `config` or `diagnostic` for a device's settings and diagnostics. */
  entity_category?: "config" | "diagnostic";
  [field: string]: unknown;
}

export interface Device {
  id: string;
  name: string;
  area_id?: string;
  [field: string]: unknown;
}

export interface Area {
  id: string;
  name: string;
  floor_id?: string;
  [field: string]: unknown;
}

export interface EntityState {
  entity_id: EntityId;
  availability: "available" | "unavailable";
  /** Tagged by `kind`: `{ kind: "light", on: true, brightness: 153 }`. `null` is unknown. */
  state: ({ kind: string } & Record<string, unknown>) | null;
  attributes?: Record<string, unknown>;
  last_changed: string;
  last_updated: string;
  last_reported: string;
}

export interface Home {
  entities: Entity[];
  devices: Device[];
  areas: Area[];
  states: EntityState[];
}

export interface Irori {
  ready(): Promise<Hello>;
  home(): Promise<Home>;
  /** `command` is the action after the dot of a service: `turn_on`, `toggle`, `set_position`. */
  command(entity_id: EntityId, command: string, data?: Record<string, unknown>): Promise<null>;
  history(entity_id: EntityId): Promise<EntityState[]>;
  summary(entity_id: EntityId, since: Date | string): Promise<unknown>;
  /**
   * How much each counter went up in every period. At most 24 entities and 9,000 periods.
   */
  totals(
    entity_ids: EntityId[],
    period: { since: Date | string; until: Date | string; per: "hour" | "day" | "month" },
  ): Promise<Totals>;
  /**
   * The settings of the extension this dashboard comes with, as far as its settings schema gives
   * them to the page. Refused for a dashboard that comes with none. When they change, the page is
   * loaded again.
   */
  settings(): Promise<Record<string, unknown>>;
  /** A `data:` URL. */
  picture(entity_id: EntityId): Promise<string>;
  on(event: "state", listener: (change: { entity_id: EntityId; state: EntityState }) => void): () => void;
  on(event: "changed", listener: () => void): () => void;
  on(event: "theme", listener: (theme: Theme) => void): () => void;
  /** Opens Irori's assistant beside the dashboard, to change it. Refused when `can.ask` is false. */
  ask(): Promise<null>;
  log(text: string): void;
}

export interface Totals {
  per: "hour" | "day" | "month";
  /** When each period starts, in the home's time zone. */
  starts: string[];
  /** For each entity, one value per period. `null` is no record, which is not 0. */
  values: Record<EntityId, (number | null)[]>;
  /** For days and months: how many hours of each period have a record. */
  hours?: Record<EntityId, number[]>;
}

export declare const irori: Irori;
export default irori;
