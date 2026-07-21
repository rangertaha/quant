# Customization — theming, localization, custom UI

> Mirrors TV docs: **Customization** (themes, custom CSS, localization, custom
> toolbar buttons, context-menu customization).

![Customization wireframe](customization.svg)

## TV feature surface

- **Themes** — built-in light/dark + `overrides`-based custom themes, runtime switch.
- **Custom CSS** — `custom_css_url` to restyle the widget.
- **Localization** — ~30 locales via the `locale` constructor option.
- **Custom toolbar buttons** — `createButton()` in the top toolbar.
- **Context-menu customization** — add/remove items per object.

## Our state

- Themes + runtime switch + `AppearancePanel` — ✅ (`lib/themes.ts`, `useTheme`).
- CSS custom properties drive all component styling — ✅ (equivalent of custom CSS).
- Localization — ⛔ (English-only, strings inline).
- Custom toolbar buttons — ⛔ (toolbar is fixed).
- Context menu — ✅ registry-driven (`contextMenuRegistry`), extensible by design.

## Plan

1. **Theme completeness** — audit that every chart/series/scale color comes from
   theme tokens (no literals in `Chart.tsx`/`drawings.ts`); add a user-defined
   theme editor in `AppearancePanel` (clone built-in → edit tokens → save into
   the layout/user-settings store).
2. **Toolbar extension point** — `toolbarRegistry`: components (bots, plugins,
   panels) can register a button/menu into named slots (`left`, `right`) —
   TV's `createButton()` as a registry.
3. **Localization (deferred, low priority)** — wrap user-facing strings in a
   `t()` helper with an `en` catalogue now so later locales are mechanical; do
   not translate yet. Registries carry `label` fields already — they become
   catalogue keys.
4. **Context menu growth** — keep adding entries via `contextMenuRegistry` as
   features land (alerts Alt+A, trading Alt+Shift+B, object actions); no
   structural work needed.

**Done when:** a saved custom theme restyles chart + drawings + panels with no
literal colors left; a panel can add a toolbar button without touching
`TopToolbar`; all new strings go through `t()`.
