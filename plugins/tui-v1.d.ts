/** JavaScript API of Vanora TUI plugins declaring apiVersion 1. */

export type JsonValue =
  | null
  | boolean
  | number
  | string
  | JsonValue[]
  | { [key: string]: JsonValue };

export interface TuiPluginManifest {
  apiVersion: 1;
  name: string;
  version: string;
  description?: string;
  tui: { entry: string };
  permissions?: { session?: "none" | "read"; [key: string]: unknown };
  [key: string]: unknown;
}

export interface Context {
  host: string;
  sessionId: string | null;
  remote: boolean;
  viewOnly: boolean;
  cwd: string | null;
}

export interface ListItem {
  id: string;
  label: string;
}

export type Control =
  | { kind: "text"; text: string }
  | { kind: "input"; id: string; label?: string; value?: string }
  | { kind: "list"; id: string; items: ListItem[]; selected?: number };

export interface PanelView {
  title: string;
  controls: Control[];
  focus?: string;
}

export interface ClientRequest {
  id: string;
  component?: string;
  operation: "getSession" | "listSessions";
}

export interface SessionSummary {
  id: string;
  name?: string | null;
  entryCount?: number;
}

export type PanelEvent =
  | { kind: "change"; id: string; value: string }
  | { kind: "select"; id: string; index: number; item: string }
  | { kind: "submit"; id: string; value: string }
  | { kind: "cancel" }
  | { kind: "result"; id: string; ok: true; value: SessionSummary | SessionSummary[] }
  | { kind: "result"; id: string; ok: false; error: string };

export interface Effect<State extends JsonValue = JsonValue> {
  panel?: PanelView;
  state?: State;
  requests?: ClientRequest[];
  status?: string;
  close?: boolean;
}

export interface Completion {
  value: string;
  label?: string;
  description?: string;
}

export interface Command<State extends JsonValue = JsonValue> {
  description?: string;
  argumentHint?: string;
  handler(args: string, context: Context): Effect<State> | null | void;
  complete?(
    input: { preceding: string; prefix: string },
    context: Context,
  ): Completion[] | null | void;
  onEvent?(
    event: PanelEvent,
    context: Context,
    state: State | null,
  ): Effect<State> | null | void;
}

export interface TuiHost {
  registerCommand<State extends JsonValue>(name: string, definition: Command<State>): void;
}

/** The synchronous function assigned to module.exports by a tui.entry. */
export type PluginSetup = (vanora: TuiHost) => undefined;
