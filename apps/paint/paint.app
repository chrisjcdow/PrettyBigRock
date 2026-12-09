# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
# Rock Art (apps/paint; note 0026, section 1; note 0040, section 5): 1.3's Paint, reading .png,
# .jpg and .bmp files and writing .png and .bmp (lib/png, lib/jpeg, lib/bmp). It may read and
# change Pictures, where it saves "Drawing N.png"; anything else the user wants it to open or
# save goes through the file picker, one file at a time. Its own folder keeps the last colour
# chosen.
# The budget: a picture it holds is up to 6 Mi pixels of 4 bytes (24 MiB), and opening another
# needs the old one still held, the file (up to 8 MiB) and a decoder's working memory (up to
# 44 MiB); so 80M, which a 3584 x 1600 screenshot opens within. (A session has 224 MiB for
# everything it runs, services/users.)
title "Rock Art"
budget 80M
windows
picker
files pictures read write
data
opens image/png image/jpeg image/bmp
icon paint
