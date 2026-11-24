// @ts-check
"use strict";

/**
 * @typedef {{filter: string, selected: number, detail: string | null, sessionStatus: string}} DemoState
 */

const entries = [
  { id: "alpha", label: "Alpha", detail: "The first demo entry." },
  { id: "bravo", label: "Bravo", detail: "The second demo entry." },
  { id: "charlie", label: "Charlie", detail: "The third demo entry." }
];

/** @param {string} filter */
function matches(filter) {
  const query = filter.trim().toLowerCase();
  return entries.filter((entry) => entry.label.toLowerCase().includes(query));
}

/**
 * @param {DemoState} state
 * @param {import("../../tui-v1").Context} context
 * @param {string} [focus]
 * @returns {import("../../tui-v1").Effect<DemoState>}
 */
function render(state, context, focus) {
  /** @type {import("../../tui-v1").Control[]} */
  const header = [
    { kind: "text", text: "Host: " + context.host },
    { kind: "text", text: "Session: " + (context.sessionId ?? "Unsaved") },
    { kind: "text", text: state.sessionStatus }
  ];
  const detail = entries.find((entry) => entry.id === state.detail);
  if (detail != null) {
    return {
      state,
      panel: {
        title: "Plugin demo · Details",
        controls: [
          ...header,
          { kind: "text", text: detail.label },
          { kind: "text", text: detail.detail },
          { kind: "text", text: "Esc returns to the list" }
        ]
      }
    };
  }

  const items = matches(state.filter);
  const selected = Math.min(state.selected, Math.max(0, items.length - 1));
  return {
    state,
    panel: {
      title: "Plugin demo",
      focus,
      controls: [
        ...header,
        { kind: "text", text: "Type to filter · Tab moves focus · Enter shows details" },
        { kind: "input", id: "filter", label: "Filter entries", value: state.filter },
        { kind: "list", id: "entries", items, selected: items.length ? selected : undefined }
      ]
    }
  };
}

/** @type {import("../../tui-v1").Command<DemoState>} */
const command = {
  description: "Open a filterable example panel",
  argumentHint: "[filter]",
  complete({ preceding, prefix }) {
    if (preceding !== "") return [];
    return matches(prefix).map(({ id, label }) => ({ value: id, label }));
  },
  handler(args, context) {
    const state = {
      filter: args,
      selected: 0,
      detail: null,
      sessionStatus: context.sessionId ? "Loading session data…" : "Session data unavailable"
    };
    return {
      ...render(state, context, "filter"),
      requests: context.sessionId ? [{ id: "current-session", operation: "getSession" }] : []
    };
  },
  onEvent(event, context, state) {
    if (state == null) return { close: true };
    switch (event.kind) {
      case "change":
        return render({ ...state, filter: event.value, selected: 0 }, context);
      case "select":
        return { state: { ...state, selected: event.index } };
      case "submit": {
        const item = event.id === "entries"
          ? entries.find((entry) => entry.id === event.value)
          : matches(state.filter)[state.selected];
        return item == null ? {} : render({ ...state, detail: item.id }, context);
      }
      case "cancel":
        return state.detail == null
          ? { close: true }
          : render({ ...state, detail: null }, context, "filter");
      case "result": {
        if (event.id !== "current-session") return {};
        const session = event.ok && !Array.isArray(event.value) ? event.value : null;
        const status = event.ok
          ? "Session data loaded · " + (session?.id ?? context.sessionId)
              + (session?.name ? "\nSession name: " + session.name : "")
          : "Session data unavailable · " + event.error;
        return render({ ...state, sessionStatus: status }, context);
      }
      default:
        return {};
    }
  }
};

/** @type {import("../../tui-v1").PluginSetup} */
module.exports = (vanora) => {
  vanora.registerCommand("plugin-demo", command);
};
