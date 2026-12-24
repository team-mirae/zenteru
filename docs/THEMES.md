# Themes

Settings (⌘,) → theme has a card for every theme, drawn in its own colours.
Click one, or choose with Tab and the arrow keys: every window changes at once,
and the choice is saved.

| | Themes that come with zenteru |
|---|---|
| Dark | sakura night (the default), takbon, kachi iro, okibi, bisaek, tamenuri, bunpil |
| Light | noerok, usuzumi |

## Add your own

A theme is one JSON file. Choose `import a file…` on the settings page, or drop
the file there. zenteru copies it to its themes folder,
`~/Library/Application Support/zenteru/themes`, and switches to it. Import
several at once and it copies them all, and switches to none.

You can also put files in that folder yourself, and edit them there. zenteru
reads it again whenever one of its windows comes to the front, so you see a
change by saving the file and switching back. Deleting a file removes its
theme.

## The file

This is a complete theme:

```json
{
  "zenteru_theme": 1,
  "name": "paper",
  "author": "you",
  "colors": {
    "background": "#ffffff",
    "foreground": "#1b1b1f",
    "accent": ["#b3261e", "#1f4fa3"]
  },
  "ansi": [
    "#1b1b1f", "#b3261e", "#1a6b2f", "#7a5200", "#1f4fa3", "#8a2a7d", "#0b6a75", "#5b5b66",
    "#5b5b66", "#c4372e", "#207a38", "#8a5d00", "#2c60bd", "#9c3a8f", "#0e7885", "#ffffff"
  ]
}
```

| key | what it is |
|---|---|
| `zenteru_theme` | The version of the format: `1`. A file for a newer format is refused with a message that says so. |
| `name` | What the card says. One line; any script. |
| `author` | Optional. Shown in the card's tooltip. |
| `colors` | The colours of the window, below. `background`, `foreground` and `accent` are required. |
| `ansi` | The terminal's 16 colours in their usual order: black, red, green, yellow, blue, magenta, cyan, white, then the same eight bright. |

Colours are written `#rrggbb`. A theme whose foreground is lighter than its
background is a dark one, and the other way round a light one; nothing else
says which it is.

### Colours

Whatever a file leaves out is worked out from what it has. *n %* means the
background, that far on its way to the foreground.

| name | what it colours | left out |
|---|---|---|
| `background` | the ground of the window (and what the glass is tinted with) | required |
| `foreground` | text | required |
| `accent` | the stain of the top bar, and what is under way or has the focus: one colour, or two for a gradient from left to right | required |
| `surface` | the status bar, side panels, the boxes of controls | 7.5 % |
| `raised` | what lies on top: questions, notices, text being composed | 13 % |
| `panel` | the command palette | 4 % (light: half way to white) |
| `line` | hairlines between surfaces; decoration only | 17 % |
| `border` | the edges of controls, and what is switched off | 46 % |
| `label` | quieter text: the status bar, notes beside settings | 80 % |
| `hint` | the quietest text there is to read: placeholders, hints | 68 % |
| `bar_text` | tab titles and buttons on the stained bar | the foreground, 35 % on to white (light: to black) |
| `on_accent` | text on the accent | the background or the foreground, whichever reads better |
| `warning`, `info`, `error` | what they say | ansi 3, 6 and 1 |
| `alert` | the ground of the password banner | the background, 32 % on to `error` (light: 22 %) |
| `selection` | selected text, and the chosen one of several | the background, 50 % on to the accent's right end (light: 28 %) |
| `cursor` | the cursor | the accent's left end |
| `fullwidth_space` | the mark that makes 全角スペース visible | 15 % |

### When something in a file is wrong

A name in `colors` that isn't in the table above is ignored, and the import
says which it was:
a slip, or a colour that only a newer zenteru has. So files work in older and
newer versions alike.

A theme can't be used when

- a required colour is missing,
- a colour isn't written `#rrggbb`,
- `ansi` doesn't have 16 colours, or
- the text has less than 3:1 contrast with its ground. Whoever chose it
  couldn't read the settings page to choose another.

The message names the file and what is wrong with it. If this happens to the
theme in use, windows are drawn in sakura night, and a notice says why, until
the file is right again.

### Programs that bring their own colours

Programs can ask for the colours (OSC 4, 10, 11 and 12) and get those of the
theme in use. One that brings its own, made for a dark ground, is hard to read
in a light theme until you tell it. In Claude Code, `/theme` →
`Auto (match terminal)` goes by the theme's ground.

## What makes a good theme

The built-in themes are files like any other, in `crates/zenteru-app/themes`,
and a test holds each of them to the 36 measurements below. They are good
targets for yours, too.

- Ratios are WCAG contrast. *ΔE* is the distance in OKLab.
- "Any backdrop" is black, white and the greys between them, behind the window.
- "Every glass" is each choice of settings → window.
- The first 32 come from the design audit of 0.1.37, the last four from the
  review of the themes that followed sakura night.

| vector | what is measured | at least |
|---|---|---|
| body-solid | text on the ground | 7 |
| body-glass | the same through every glass, over any backdrop | 6.5 |
| dim-solid | dim text (SGR 2) on the ground | 4.5 |
| dim-glass | the same, `frosted` and `glass`, over any backdrop | 2.5 |
| bright-black-solid | ansi 8 (comments, suggestions) on the ground | 4.5 |
| bright-black-glass | the same, `frosted` and `glass`, over any backdrop | 2.5 |
| ansi-solid | the weakest of ansi 1–6 on the ground | 4.5 |
| bright-solid | the weakest of ansi 9–14 on the ground | 4.5 |
| ansi-glass | the weakest of ansi 1–6 through every glass, over any backdrop | 3 |
| white-on-black | ansi 7 on ansi 0 | 4.5 |
| on-ansi | ansi 0 or 15, the better one, on each of ansi 1–6 | 4.5 |
| selected | text on the selection | 4.5 |
| block-cursor | the letter under a block cursor | 4.5 |
| label | labels on the ground through every glass, over any backdrop | 4.5 |
| status | labels on the status bar, over any backdrop | 4.5 |
| bar | tab titles on the stained bar, over any backdrop | 4.5 |
| button | the labels of the bar's buttons, over any backdrop | 4.5 |
| gap | the active tab against the bar | 1.2 |
| hint | hints on the command palette | 4.5 |
| chosen-row | text on the palette's chosen row | 4.5 |
| chosen-edge | that row against the palette | 1.3 |
| accent-text | text on both ends of the accent | 4.5 |
| safe-button | the label of a filled button | 4.5 |
| border | the edges of controls against the ground | 3 |
| raised | text on questions and notices | 7 |
| warning, error | each on the ground | 4.5 |
| banner | text on the password banner | 6 |
| accent-vs-error | either end of the accent from `error` | ΔE 0.12 |
| hues | the closest two of ansi 1–6 | ΔE 0.1 |
| diff | red from green, to a red-green colour-blind eye | ΔE 0.1 |
| zenkaku | the full-width space's mark on the ground | 1.15, at most 2 |
| menu-row | text on the completion menu's chosen row, from end to end | 4.5 |
| grey-on-grey | ansi 7 on ansi 8, or 8 on 7: a waiting message in Claude Code's "ANSI colors only" themes | 2.5 |
| selected-colour | the weakest of ansi 1–6 on the selection | 2.5 |
| zenkaku-glass | the full-width space's mark on the ground, `frosted` and `glass`, over any backdrop | ΔE 0.04 |

sakura night is older than all this and misses seven of them:
bright-black-solid (2.85), bright-black-glass (1.75), border (2.85),
accent-vs-error (0.074), hues (0.055), menu-row (4.26) and zenkaku-glass
(0.020). The test knows those seven; any other theme has to meet them all.

## Build one in

1. Put its file in `crates/zenteru-app/themes`, named after the theme.
2. Add a line for it to `BUILT_IN` in `crates/zenteru-app/src/themes.rs`.
3. Run `cargo test -p zenteru-app themes`. The arithmetic behind the
   measurements is in the same file.
