hl.config({
  general = { layout = "dwindle", gaps_in = 5, gaps_out = 10, border_size = 2 },
  dwindle = { preserve_split = true },
  animations = { enabled = false },
  misc = { disable_hyprland_logo = true, disable_splash_rendering = true },
  xwayland = { enabled = false },
})
hl.monitor({ output = "WAYLAND-1", mode = "1920x1080@60", position = "1920x0", scale = 1 })
hl.monitor({ output = "HDMI-A-1", mode = "1920x1080@60", position = "0x0", scale = 1, reserved_area = { bottom = 24 } })
