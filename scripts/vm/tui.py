# A stand-in for a full-screen TUI: the alternate screen, repainted RATE
# times a second with ASCII, 한글 and かな in a few colours (a spinner and a
# counter change every frame; PART of the rows are rewritten each time).
import os, sys, time
rate = float(sys.argv[1]) if len(sys.argv) > 1 else 30.0
part = float(sys.argv[2]) if len(sys.argv) > 2 else 1.0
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
        out.write("".join(buf))
        out.flush()
        n += 1
        d = 1.0 / rate - (time.monotonic() - t)
        if d > 0:
            time.sleep(d)
except KeyboardInterrupt:
    pass
finally:
    out.write("\x1b[?25h\x1b[?1049l")
    out.flush()
