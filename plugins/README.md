# TUI plugins

A plugin package can declare a local TUI entry alongside its existing backend runtime and
resources. The TUI discovers packages through the same `--plugin` paths, settings, project plugin
directory and user plugin directory as backend plugins. A project package requires explicit project
trust or a matching saved package hash. `--no-plugins` disables frontend discovery too. The local
TUI loads the frontend when you connect to a remote Vanora host.

The [v1 type declarations](tui-v1.d.ts) describe the JavaScript interface.
The manifest's `apiVersion` identifies the plugin interface version. The Rust
crate's Cargo version tracks the Rust SDK API. JavaScript authors can reference
the declarations in JSDoc for editor completion. The example uses this pattern
and runs as CommonJS JavaScript in Vanora.

## Try the example

With Vanora installed, run this command from the SDK checkout.

```sh
vanora --plugin "$PWD/plugins/examples/plugin-demo"
```

If Vanora opens the sign-in panel at startup, press Esc to return to the prompt.
Type `/plugin` to find `/plugin-demo` in completion, then run it. Type a filter such as `br` and
press Enter to view Bravo. Tab moves focus between the list and filter. In the list, the arrow
keys change the selection. Esc returns from the detail view and another Esc closes the panel.
`/plugin-demo br` opens with the same filter. Tab completion after the command also suggests
matching filter values. Run `/help plugin-demo` to see the command's description and argument
hint. Plugin commands are available in idle, writable sessions.

Open a configured host with `/host` and run `/plugin-demo` in that host's tab. The panel shows
the host and session that supplied its data. Use the regular tab shortcuts or click the tab
strip in fullscreen mode to switch hosts while a panel is open. Returning to the original
tab restores its panel.

## Manifest and registration

The example declares the frontend and its access in `plugin.json`.

```json
{
  "apiVersion": 1,
  "name": "plugin-demo",
  "version": "0.1.0",
  "tui": { "entry": "tui.js" },
  "permissions": { "session": "read" }
}
```

`tui.entry` is a UTF-8 JavaScript file inside the package. It can be used with any supported
backend `runtime`. Each entry uses the API for its host.
The frontend exports a CommonJS setup function and registers slash commands during setup. A
frontend runs in a QuickJS context with time and memory limits. The host exposes session
operations through `requests`.

```js
module.exports = (vanora) => {
  vanora.registerCommand("hello-panel", {
    description: "Open a greeting panel",
    argumentHint: "[name]",
    complete({ prefix, preceding }, context) {
      if (preceding || !"vanora".startsWith(prefix)) return [];
      return [{ value: "vanora", label: "Vanora", description: "Greet Vanora" }];
    },
    handler(args, context) {
      return { panel: {
        title: "Greeting",
        controls: [{ kind: "text", text: "Hello " + (args || "world") }]
      }};
    }
  });
};
```

`registerCommand` takes the name without the slash. Vanora uses the registration for execution,
help, and completion. Omit `argumentHint` for a command that takes no arguments. With a hint,
`handler(args, context)` receives the trimmed argument string, or an empty string when the user
supplies none. A dynamic completer receives the argument text before the current token as
`preceding` and the current token as `prefix`. Built-in commands and aliases, existing session
commands, and earlier frontend registrations take precedence when names collide. Commands from
one package must have unique names.

Each callback receives the current panel's context with `host`, `sessionId`, `remote`,
`viewOnly`, and `cwd` when known. A panel stays bound to the host and session from its command
invocation. JavaScript callbacks complete synchronously. The host applies their effects and
runs requested operations asynchronously. A failing callback is reported by Vanora.

## Panels, events, and operations

`handler` and `onEvent(event, context, state)` return an object with optional effects.

| Field | Meaning |
| --- | --- |
| `panel` | A new or replacement panel with `title`, `controls` and optional `focus` by control ID |
| `state` | JSON passed to the next event for this panel instance |
| `requests` | Asynchronous client operations requested by the panel |
| `status` | A message in Vanora's status line |
| `close` | Set to `true` to close the panel |

A panel accepts text, input and list controls.

| `kind` | Fields |
| --- | --- |
| `text` | `text`, which may contain multiple lines |
| `input` | `id`, `label`, and `value` |
| `list` | `id`, `items` with `id` and `label`, and optional zero-based `selected` |

Preserve the same control IDs across updates to keep focus and keyboard state. Vanora routes
events by `kind`.

| Event | Fields |
| --- | --- |
| `change` | Input `id` and edited `value` |
| `select` | List `id`, zero-based `index`, and selected `item` ID |
| `submit` | Control `id` and `value`. A list submits its item ID |
| `cancel` | Escape. Return a replacement view to stay open |
| `result` | Request `id`, `ok`, and either `value` or `error` |

A request has an `id`, optional `component` control ID, and an `operation`. `getSession` reads
metadata for the current session and `listSessions` lists sessions visible through the bound
host. Both require `permissions.session` set to `"read"` and use the host's existing access rules.
A summary contains `id` and, when available, `name` and `entryCount`. The list operation returns
an array of summaries.

Omit `component` to receive the result at the panel itself. Results for removed components
or closed panels are discarded. State and operations belong to one panel instance, so another
tab or host cannot pick up its pending result. Closing a panel drops its pending requests.
Running `/reload` replaces frontend registrations and closes existing plugin panels. For
project plugins loaded with a saved trust hash, editing any package file invalidates that
hash. Trust the updated package with `/trust` before reloading it.

Vanora uses the [TUI SDK](../README.md) to mount these controls in a popup.
The same components and event contract can support future sidebar or footer mounts.
