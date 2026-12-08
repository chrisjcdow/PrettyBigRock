# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
# The screenshot tool (docs/design/0040-pictures-screenshots-wallpapers.md, section 4). The
# desktop starts it when Print Screen is pressed; it asks the display server for one picture,
# which only it may (`screenshot`, a system app's alone, and only once for each press), saves it
# to Pictures as PNG, and ends. It sees no files but Pictures.
title "Screenshot"
budget 56M
screenshot
files pictures read write
windows
hidden
