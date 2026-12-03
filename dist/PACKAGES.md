# Recommended packages (Arch / CachyOS)

Veil provides the session: compositor, bar, launcher, power menu, clipboard
and wallpaper. It does not ship its own apps; install whatever fits. The
ones below are what the author runs and binds in `config.toml`.

| Role | Package | Default bind |
|---|---|---|
| Terminal | `kitty` | Alt+Enter |
| Browser | `helium-browser` (AUR) | Alt+B |
| Files | `dolphin` | Alt+E |

Also useful on a bare session: `pipewire` + `wireplumber` (audio),
`polkit` (privilege prompts), and a font package such as `ttf-dejavu`.

Bind your own apps in `~/.config/veil/config.toml`; each launch bind also
gets a bar tile:

```toml
[keybinds]
apps = [
  ["enter", "kitty"],
  ["b",     "helium-browser"],
  ["e",     "dolphin"],
]
```


## Authentication prompts (polkit)

Veil runs its own PolicyKit agent for password prompts. If you use another
agent (DankMaterialShell, `polkit-gnome`), turn Veil's off in
`~/.config/veil/config.toml` (or Settings, General):

```toml
[polkit]
shell = false
```

With it on, Veil's agent stays idle on its own when another agent already
serves the session or when Veil was not started from a login session.

## Portals (file chooser, screen sharing)

Browsers and most GTK/Qt apps open "Open/Save" dialogs through
`xdg-desktop-portal`. Veil publishes its session environment to D-Bus at
startup and ships `veil-portals.conf` (installed by `install-session.sh`) so
the right backends are picked:

| Role | Package |
|---|---|
| Portal frontend | `xdg-desktop-portal` |
| File chooser, app chooser, print, settings | `xdg-desktop-portal-gtk` |
| Screen capture / screenshot | `xdg-desktop-portal-wlr` |
| Secrets (browser passwords) | `gnome-keyring` |

A veil nested under another compositor leaves the activation environment
alone; set `VEIL_NO_ENV_EXPORT=1` to opt out in a real session too.
