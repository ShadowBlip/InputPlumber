# Acer Predator Atlas 8

The `Acer Atlas 8` composite combines the ordinary xpad gamepad with the two
vendor HID interfaces of USB controller `0502:f901`. The device configuration
matches Acer systems with the `F900_PTG` baseboard.

The native Acer source handles the following reports:

| Interface | Report | Capability |
| --- | --- | --- |
| 1 | `9e 00 00 05 00 ...` | Guide tap, including a synthesized release |
| 1 | `9a`, byte 1 bit 1 | RightPaddle1 (M1) |
| 1 | `9a`, byte 1 bit 2 | LeftPaddle1 (M2) |
| 1 | `9a`, 16-bit codes at bytes 3 and 5, during a rear hold | up to two other held buttons |
| 1 | `9b`, during a rear hold | sticks and triggers |
| 2 | `37 81 ff` / `37 00 00` | QuickAccess press/release |
| 2 | Keyboard report `03`, modifier `08`, Tab usage | Guide hold action |
| 2 | Keyboard report `03`, F22 usage | QuickAccess2 hold action |

The Guide tap is a notification rather than a persistent button state: the
firmware sends no matching release. The source emits an 80 ms Guide pulse.
Repeated notifications during that pulse are ignored without extending it.
Paddle snapshots (`9b`) and unrelated reports do not alter button state.
Presses are handled from the first report, without requiring an initial idle
report.

The report layouts were captured on a PA08-I51 with BIOS V1.05, EC 1.3 and USB
controller release 0105. Ordinary controls and force feedback continue through
xpad.

The controller only sends `9a` rear button reports in its "System Hotkeys" rear
button mode. In its default "Macro" mode it sends the rear buttons' stored
mapping instead (for example as RB and B), or nothing. The source reads the mode
with command `26` on interface 1 and, if needed, selects the System Hotkeys mode
with command `24 01 01`. It restores the previous mode when it stops. Neither
command saves anything in the controller's flash.

While a rear button is held, the controller stops its XInput reports. Instead it
names up to two other held buttons in `9a` and sends the sticks and triggers in
`9b`. The source emits these during the hold. Afterwards xpad only reports
changes against its state from before the hold, so at the end of the hold the
source reads that state from the xpad event device and emits it for every button
and axis the hold changed. A button or trigger held through a rear button press
therefore stays held.

## Steam integration

The default `xbox-elite` target provides a familiar gamepad layout and independent
rear buttons. QuickAccess is represented as the target's Guide+A shortcut.
The default input profile maps QuickAccess2 to Screenshot, so a right-button
hold does not open a second menu.

The `deck-uhid` target provides Steam Deck-compatible reports with separate Guide
and QuickAccess controls. For this composite it advertises the name
`Predator Atlas 8 Controller`, using InputPlumber's existing generic emulated
product ID. To select it for the current session, find the Atlas composite ID
with `inputplumber devices list`, then run:

```sh
inputplumber device <id> targets set deck-uhid mouse keyboard
```

This replaces the current output devices. The UI or game must rediscover the
controller. Device names, button labels and artwork shown by Steam or SDL may be
overridden by those applications; an advertised controller name is not a promise
of dedicated Atlas artwork. GPU power controls and other Steam performance-menu
features are platform integrations, separate from InputPlumber's input support.

In an attended test on Bazzite 45.20261207, Linux exposed the advertised Atlas
name, while Steam displayed **SteamOS Handheld Controller** with a Steam Deck
diagram. Atlas-specific Steam branding therefore remains a client integration
requirement even when native input handling and the advertised name are correct.

Native source handling does not require the older `acer_atlas8_hid_type1` and
`acer_atlas8_hid_type2` generic capability maps. Existing configurations that
reference them still select the native source by VID/PID and interface number.

Related hardware investigation:
[InputPlumber issue 759](https://github.com/ShadowBlip/InputPlumber/issues/759).
