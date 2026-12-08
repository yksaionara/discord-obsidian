# Themes

Settings → Appearance shows the window in one of the themes Discord Obsidian comes with,
or one of the person's own. Each is a full set of the colours of the Slint
global `Theme` (`ui/theme.slint`), plus whether it's dark, which sets the
std-widgets' colour scheme and the scrollbars'. `src/ui/theme.rs` holds the built-in ones as
`BUILT_IN`; `ui/theme.slint` says what each colour paints. The choice
is kept in `layout.json` as `theme`, the theme's id, and applied before the
window's first frame, and again to a window made anew. An id Discord Obsidian doesn't
know, or a deleted theme's, shows Discord's Dark; `bonfire`, Dark's id before
Appearance named it so, finds it.

## Discord's themes

Appearance shows Discord's own rows first, as its client does. **Default
Themes**: Light, Ash, Dark and Onyx as swatches, the chosen one ringed in
blurple with a check, and after them the sync button. **Sync with computer**
follows the system's mode as Dark or Light (`theme_sync` in `layout.json`):
on Windows, Settings' app mode, `AppsUseLightTheme`, read every 2 s;
elsewhere, the window's theme as winit has it. Choosing a theme stops it.
**Color Themes**: Discord's 21 gradients, by their names in its client.
Then **More Themes**, Discord Obsidian's own and the community palettes as
cards, and the person's own.

Each of Discord's themes is built from its client's colour tokens (its
`--background-base-lowest`, `-lower`, `-low` and `--background-surface-high`
per theme, read from its public bundle) by `theme::discord`, which maps them
as Bonfire mapped Dark (below): grounds from the background variables;
hovers, selections and lines as Discord's grey wash, `#97979f`, over them at
the opacities read off Dark, and borders as much stronger as each theme's
`--border-subtle` is (Light's 2.3 times Dark's, Onyx's 1.65), so Onyx's black
panels stay apart. Dark is Bonfire's mapping itself. A colour theme is
flat: Discord lays its grounds over the gradient, black at 70% on a dark one
and white at 80% on a light one; Discord Obsidian lays them over the
gradient's first colour for the server list and sidebar and its average for
the chat, keeps Dark's or Light's raised surfaces as Discord does, and keeps
blurple. Its swatch shows the gradient's ends, or its first and middle
colours where it ends where it began.

## Custom themes

New theme opens the theme maker on a copy of the theme shown; START FROM
swaps it for a copy of any other. Nobody has to know colour codes: YOUR
COLOURS asks for two, the background and the accent, each from a row of ready
colours or a picker (a square of a hue's shades and a rainbow for the hue,
`ColourPicker`), and `theme::generate` works every other colour out from them:
on a dark background the rail and sidebar step darker and raised surfaces
lighter, text is a near-white tinted by the background, and the theme is dark
when the background's luminance is under 0.35; on a light one the steps go
the other way, with dark text and light tooltips. Text on the accent is dark
on a pale accent and white otherwise. FINE-TUNE EVERY COLOUR lists each colour
by what it paints ("Server list", "Chat background", `theme::label`), and a
click on one opens the picker for it alone. Each change shows at once, even
mid-drag, so the whole window is the preview. Save keeps the theme and chooses it; Cancel, leaving
Appearance or closing settings shows the theme from before. A saved theme's
card has a pencil that opens it again to rename, change or delete it;
deleting the chosen one shows Discord's Dark. A window rebuilt while the editor is open,
as closing to the [tray](tray.md) does, drops the unsaved edit.

## Vencord and BetterDiscord themes

IMPORT A VENCORD OR BETTERDISCORD THEME, under the theme cards, takes a
theme's `https://` address or a `.css` file on the computer, and QuickCSS
laid over it. `obsidian_core::css_theme::load` downloads the theme, at most
2 MiB, and puts the `https://` stylesheets it `@import`s first, one level
deep and at most eight. A `.theme.css` usually only imports its real
stylesheet. `css_theme::translate`, ported from RustCord's Rencord, then
reads the custom properties set on `:root`, `html`, `body` and the dark theme
classes, ignoring light-only rules. It resolves `var()` with fallbacks,
`calc()`, `hsl()` and `rgb()`, and gives up on variables that refer to
themselves or fan out past 2,000 substitutions. Each of Discord's
variables (`--background-primary`, `--text-normal`, `--brand-experiment`
and the like, older and newer names) fills a slot. `theme::imported` makes a
theme from the chat's background and the accent as `theme::generate` does,
then paints each colour the theme names over it, laying a see-through one
on the chat's background. The theme maker opens on the result, named after
the file, to change and save like any other. Layout, fonts and pictures
don't carry over.

## Kept themes

`layout.json` keeps them in `custom_themes`, in the order Appearance shows
them after the built-in ones:

```json
{
  "id": "custom:1",
  "name": "Plum",
  "base": "yap",
  "dark": true,
  "colours": { "rail": "#111215", "chat": "#2a1a3a", "row-hover": "#1a1b20" }
}
```

`base` is the built-in theme the first copy came from (a copy of a custom
theme takes its base). Discord Obsidian writes every colour, but a colour that's missing,
such as one added in a later version, or that isn't a colour, takes the
base's value, and a name Discord Obsidian doesn't know is ignored, so themes survive new
colours. Ids are `custom:` and a number, and no built-in id has a colon, so
they can't collide; on reading, Discord Obsidian gives a fresh one to any custom theme
whose id isn't of that form or repeats another's. The editor's rows are a
Slint model only while it's open; otherwise a custom theme costs its parsed
colours and a card.

| Theme | Id | Dark | Accent | From |
| --- | --- | --- | --- | --- |
| Light | `light` | no | blurple | Discord's Light theme |
| Ash | `ash` | yes | blurple | Discord's Ash theme |
| Dark | `dark` | yes | blurple | Discord's Dark theme, once Bonfire; the default |
| Onyx | `onyx` | yes | blurple | Discord's Onyx theme |
| Mint Apple … Sepia | `mint-apple` … `sepia` | as Discord's | blurple | Discord's colour themes |
| Obsidian | `yap` | yes | marigold | Discord Obsidian's own |
| Midnight | `midnight` | yes | violet | Discord Obsidian's own |
| Catppuccin Mocha | `catppuccin-mocha` | yes | mauve | [Catppuccin](https://github.com/catppuccin/catppuccin) |
| Dracula | `dracula` | yes | purple | [Dracula](https://draculatheme.com/contribute) |
| Nord | `nord` | yes | frost nord8 | [Nord](https://www.nordtheme.com/docs/colors-and-palettes) |
| Gruvbox Dark | `gruvbox-dark` | yes | orange | [Gruvbox](https://github.com/morhetz/gruvbox) |
| Tokyo Night | `tokyo-night` | yes | blue | [Tokyo Night](https://github.com/tokyo-night/tokyo-night-vscode-theme), Night style |
| Catppuccin Latte | `catppuccin-latte` | no | mauve | [Catppuccin](https://github.com/catppuccin/catppuccin) |
| Rosé Pine Dawn | `rose-pine-dawn` | no | rose | [Rosé Pine](https://rosepinetheme.com/palette/) |
| Sakura | `sakura` | no | blossom pink | Discord Obsidian's own |

The palettes of Catppuccin, Dracula, Nord, Gruvbox, Tokyo Night and Rosé Pine
are published under the MIT licence; thanks to their authors. For Tokyo
Night, the steps between its grounds and text (bg_highlight, fg_gutter, dark3,
dark5) are named as folke's tokyonight.nvim names them. Discord Obsidian takes their
colours, not their names for UI parts, so each mapping is Discord Obsidian's:

- The ground steps go rail, sidebar, chat from the deepest to the one text
  sits on, with raised surfaces (popovers, reactions, stage tiles) and the
  composer one step off the chat. Where a palette has no shade below its
  background (Nord's nord0, Tokyo Night's bg_dark), the rail, panel and edge
  darken it, and hover and some row grounds are halfway mixes of two palette
  colours.
- Text, secondary, muted and faint take the palette's text ramp; faint keeps
  at least 2.5:1 against the sidebar, near Yap's 2.8:1.
- Content on the accent and on red (on-accent, on-danger) takes the palette's
  darkest or lightest colour, whichever reads; on pastel accents, as in
  Catppuccin and Tokyo Night, that's dark.
- Light themes wash hovers with a dark overlay (black, or the palette's text
  colour) instead of white, sweep skeletons with a white band, and draw the
  tooltip light, since its text is the theme's text colour.

Dark (once Bonfire) maps Discord's Dark theme from the CSS variables of its web client
(`.theme-dark` with `.theme-darker`, which is what its settings call Dark;
`.theme-dark` alone is Ash, `.theme-midnight` Onyx), read from the public
bundle: the rail and sidebar are `--background-base-lowest` (#121214), the chat
`--background-base-lower` (#1a1a1e), the account panel and composer
`--background-base-low` (#202024), raised surfaces and the tooltip
`--background-surface-high` (#242429), text `--text-default`, muted
`--text-muted`, links `--text-link`, the accent
`--control-primary-background-default` (blurple, #5865f2, hover #4452bb, white
on it), red `--control-critical-primary-background-default` (#d22d39), live
`--status-positive`, and hovers, selections, lines and secondary buttons the
`--interactive-background-*`, `--border-subtle` and
`--control-secondary-background-*` washes laid over their grounds. It carries
no Discord name or logo.

Discord role colours stay as servers set them, and some read faintly on a
light theme; Discord Obsidian doesn't adjust them yet.
