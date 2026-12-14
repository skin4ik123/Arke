# Prostor's motion

Artur (13.12.2026): «все анимации наши, крутые, в стиле мак ос и быстрые и дешёвые», worked out
carefully, for 60, 75, 120 and 144 Hz screens. This is how Prostor moves, and why.

## What moves, and how

| Surface | Time | Curve | Travel | Opacity |
|---|---|---|---|---|
| Context menu, submenu, dropdown (`menu_enter` + `fade_in`) | 200 ms | `spring_soft` | comes down 14 px (`MENU_DROP`), cut off by its window as Windows 11's menus unroll | full by 40 % |
| Tooltip (`menu_enter` + `tip_in`) | 200 ms | `spring_soft` | settles 4 px | full by half way |
| Dialog panel (`enter`, `DIALOG_RISE`) | 240 ms | `spring_soft` | rises 24 px while its veil fades in | veil: as Flyout |
| Preview pane, another item chosen | 240 ms | `spring_soft` | 12 px from below, once per item | as Flyout |
| Flyout, dialog, toast, card, panel (`enter` + `slide_in`) | 240 ms | `spring_soft` | 6 / 12 / 16 px (`NUDGE`, `SLIDE`, `SLIDE_LG`) | full by 70 % |
| Start's launcher (`rise`) | 320 ms | `spring_soft` | 56 px out of the taskbar's side (`START_RISE`), clipped by its window as Windows 11's Start | as above |
| Overview of the windows (Win+Tab, `taskbar/overview.rs`) | 440 ms out, 340 ms back | `spring_soft` | each window's live picture (DWM) from its place, or its taskbar button, to a grid cell | wallpaper and dim full by half way; titles from 60 % |
| A folder's rows or tiles after navigating or switching tabs (`Cue::cascade`) | 240 ms each, 16 ms apart down the first 12 rows (tiles: a third of a step more along a row) | `spring_soft` | 36 px (`CASCADE`): from the right going in or forward, the left going back or up, below elsewhere | each full by a third of its time |
| A folder's other contents (photos, a message) after navigating (`Cue::arrive`) | 240 ms | `spring_soft` | 28 px, as above | from 25 %, full by 40 % |
| A new tab on the strip (`tabstrip::Births`) | 240 ms | `spring_soft` | grows from no width to its own | full by half way |
| Mouse wheel over a file list (`scrollbar::wheel_glide`) | 220 ms a notch, notches adding up | ease-out cubic | to where the notches add up | — |
| Alt+Tab (`taskbar/overview.rs` `switch`) | quick: none; held 180 ms: the overview's flight | `spring_soft` | the overview's, the chosen picture lit | as the overview |
| Taskbar: program starting from its button | 560 ms a hop, until a window shows (6 s at most) | parabola | 7 px up | — |
| Taskbar: the window in front's line | 240 ms | `spring_soft` | grows 6 → 16 px | — |
| Leaving (menus, flyouts) (`exit`) | 120 ms | linear fade, eased-in move | small | linear |
| Hover highlight fading after the pointer left | 160 ms | linear | — | linear |

`spring_soft` is a spring a little under critical damping (ζ 0.78, ω 12 over the animation's
time): 98 % of the way at 30 % of the time, passing the target by about 2 % and settled by 80 %.
That is the macOS feel without bounce: things arrive fast and land softly.

## Auto

"Auto" follows Windows' "Animation effects" and is off only with no graphics adapter (software
drawing). It no longer turns off for a processor's name (Pentium, Celeron…): the ship PCs'
Pentium with Intel graphics drew everything off. Where frames really come late (half of 30, each
3 frames missed), animation pauses for a minute (`motion: … came late` in arke.log). The decision
is logged at start: `motion: Auto animates: …`.

## Principles

1. **Time, not frames.** Every animation is a function of the time since it started (GPUI's
   `Animation`, or a `Cue`'s clock), so it takes the same time at 60 Hz and 144 Hz; a faster screen
   only draws more steps of it. Nothing counts frames.
2. **Cheap properties only.** Offsets and opacity: no layout changes (sizes animate only on tiny
   elements such as the taskbar's line), no blur, no scale (GPUI can't scale a subtree).
3. **Seen at once.** Opacity is full early; the spring finishes the move. Only a folder's rows
   start blank, and the first is in by 80 ms: the cascade is the one moment meant to be noticed
   (Artur, 14.12: «никакого вау эффекта нет»).
4. **Arrival follows the way gone.** Into a folder from the right, back or up from the left.
5. **Never in the way.** Choosing something closes at once; only dismissing fades. Elements are
   laid out in their final place from the first frame, so a click during an animation lands.
6. **Off when it should be.** Windows' "Animation effects" off, Settings › Animations › Off, or a
   computer that can't draw it smoothly right now (Auto: a pause of a minute after half of 30
   frames came late, a menu's or tip's first three frames not counted because Windows takes a
   moment to show their window).

## Still to do

- Windows' own window animations: minimizing goes into Prostor's taskbar button (0.1.30, DWM's
  own animation pointed at the button); the overview of the windows replaces Task View (0.1.31).
  Alt+Tab is Prostor's too (0.1.36): a quick press switches as Windows' does, held it opens the
  overview with the chosen window lit.
