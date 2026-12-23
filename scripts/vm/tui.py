# A stand-in for a full-screen TUI: the alternate screen, repainted RATE
# times a second with ASCII, 한글 and かな in a few colours (a spinner and a
# counter change every frame; PART of the rows are rewritten each time).
#
#     tui.py [RATE [PART [slow|sync]]]
#
# slow: a repaint goes out in four writes a millisecond apart, like a
# program that takes its time; sync: the same, bracketed as a synchronized
# update (mode 2026), which a terminal draws only once it is complete.
import os, sys, time
rate = float(sys.argv[1]) if len(sys.argv) > 1 else 30.0
part = float(sys.argv[2]) if len(sys.argv) > 2 else 1.0
how = sys.argv[3] if len(sys.argv) > 3 else ""
cols, rows = os.get_terminal_size()
wide = "한글텍스트를그리는데드는비용ひらがなカタカナ漢字日本語"
out = sys.stdout
out.write("\x1b[?1049h\x1b[?25l")
n = 0
try:
    while True:
        t = time.monotonic()
        buf = ["\x1b[H"]
        for y in range(rows):
            if part < 1.0 and (y * 7 + n) % 100 >= part * 100 and n > 0:
                buf.append("\x1b[%d;1H" % (y + 2))
                continue
            if y % 3 == 2:
                s = "".join(wide[(x + y + n) % len(wide)] for x in range((cols - 12) // 2))
            else:
                s = "".join(chr(33 + (x * 7 + y + n) % 94) for x in range(cols - 12))
            buf.append("\x1b[38;5;%dm%s\x1b[0m %6d\x1b[K" % (y % 6 + 9, s, n))
            if y < rows - 1:
                buf.append("\r\n")
        text = "".join(buf)
        if how:
            if how == "sync":
                out.write("\x1b[?2026h")
            quarter = len(text) // 4 + 1
            for i in range(0, len(text), quarter):
                out.write(text[i:i + quarter])
                out.flush()
                time.sleep(0.001)
            if how == "sync":
                out.write("\x1b[?2026l")
        else:
            out.write(text)
        out.flush()
        n += 1
        d = 1.0 / rate - (time.monotonic() - t)
        if d > 0:
            time.sleep(d)
except KeyboardInterrupt:
    pass
finally:
    out.write("\x1b[?2026l\x1b[?25h\x1b[?1049l")
    out.flush()
