"""Compares two haptics recordings (unwired.exe --measure <label>): for each test
segment, the vibration strength from the controller's accelerometer and the mic level, in dB.

  python dev/haptics_compare.py logs/measure/usb2 logs/measure/bt3

The accelerometer (250 Hz) is the controller itself, so it doesn't depend on the mic: 150 Hz vibration
aliases into the band below 125 Hz, but its energy still counts. The mic covers higher frequencies.
Difference B − A per segment: about 0 dB means the same; negative means weaker in B.
"""
import csv
import math
import sys
import wave
from array import array
from pathlib import Path


def lin_fit(xs, ys):
    n = len(xs)
    mx, my = sum(xs) / n, sum(ys) / n
    sxx = sum((x - mx) ** 2 for x in xs)
    k = sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / sxx
    return k, my - k * mx


def load(dir_):
    d = Path(dir_)
    segs = [(int(r['start_frame']), int(r['end_frame']), r['name']) for r in csv.DictReader(open(d / 'segments.csv', encoding='utf-8'))]
    play = [(int(r['host_us']) + int(r['est_latency_us']), int(r['frame'])) for r in csv.DictReader(open(d / 'play.csv'))]
    play = [p for p in play if p[1] > 0]
    k_play, b_play = lin_fit([p[1] for p in play], [p[0] for p in play])  # game frame → host_us
    imu = [(int(r['host_us']), int(r['ax']), int(r['ay']), int(r['az'])) for r in csv.DictReader(open(d / 'imu.csv'))]
    mic = None
    if (d / 'mic.wav').exists() and (d / 'mic_times.csv').exists():
        w = wave.open(str(d / 'mic.wav'))
        ch, sw, sr = w.getnchannels(), w.getsampwidth(), w.getframerate()
        raw = w.readframes(w.getnframes())
        if sw == 2:
            a = array('h', raw)
            x = [a[i] / 32768 for i in range(0, len(a), ch)]
        elif sw == 4:
            import struct
            n = len(raw) // 4
            fl = struct.unpack(f'<{n}f', raw)
            x = list(fl[::ch])
        else:
            raise SystemExit(f'mic.wav: {sw * 8}-bit format is not supported')
        mt = [(int(r['host_us']), int(r['frame'])) for r in csv.DictReader(open(d / 'mic_times.csv'))]
        k_mic, b_mic = lin_fit([m[0] for m in mt], [m[1] for m in mt])  # host_us → mic frame
        mic = (x, sr, k_mic, b_mic)
    return segs, (k_play, b_play), imu, mic


def hp(x, fs, fc=60.0):
    a = math.exp(-2 * math.pi * fc / fs)
    y, px, py = [], 0.0, 0.0
    for v in x:
        py = a * (py + v - px)
        px = v
        y.append(py)
    return y


def db(v):
    return 20 * math.log10(v) if v > 0 else -200.0


def imu_rms(imu, t0, t1):
    """Vibration strength: RMS deviation of |a| from its mean in the window (accelerometer units)."""
    vals = [math.sqrt(ax * ax + ay * ay + az * az) for t, ax, ay, az in imu if t0 <= t < t1]
    if len(vals) < 3:
        return 0.0
    m = sum(vals) / len(vals)
    return math.sqrt(sum((v - m) ** 2 for v in vals) / len(vals))


def find_sync_offset(segs, play, imu):
    """Delay to the controller: where the accelerometer first jolts after the sync segment."""
    k, b = play
    s0 = next(s for s in segs if s[2] == 'sync')
    t = k * s0[0] + b
    quiet = imu_rms(imu, t - 600_000, t - 100_000) or 1.0
    for dt in range(0, 400_000, 2_000):
        if imu_rms(imu, t + dt, t + dt + 20_000) > quiet * 6:
            return dt
    return 30_000


def measure(dir_):
    segs, play, imu, mic = load(dir_)
    k, b = play
    off = find_sync_offset(segs, play, imu)
    noise_imu = imu_rms(imu, k * segs[0][0] + b - 900_000, k * segs[0][0] + b - 300_000)
    res = {}
    mic_hp = None
    if mic:
        x, sr, km, bm = mic
        mic_hp = hp(x, sr)
    for a_, b_, name in segs:
        t0 = k * a_ + b + off
        t1 = k * b_ + b + off + 40_000  # +40 ms: the actuator's tail
        key = name.split(' #')[0]
        v_imu = imu_rms(imu, t0, t1)
        v_mic = None
        if mic_hp:
            m0 = int(km * t0 + bm)
            m1 = int(km * t1 + bm)
            seg = mic_hp[max(0, m0):max(0, m1)]
            if seg:
                v_mic = math.sqrt(sum(s * s for s in seg) / len(seg))
        res.setdefault(key, []).append((v_imu, v_mic))
    return res, off, noise_imu


def avg_db(vals):
    v = [x for x in vals if x]
    return db(sum(v) / len(v)) if v else None


def main():
    if len(sys.argv) < 3:
        raise SystemExit(__doc__)
    A, B = sys.argv[1], sys.argv[2]
    ra, oa, na = measure(A)
    rb, ob, nb = measure(B)
    print(f'A = {A}  (delay to controller {oa / 1000:.0f} ms, accelerometer noise {db(na):.1f} dB)')
    print(f'B = {B}  (delay to controller {ob / 1000:.0f} ms, accelerometer noise {db(nb):.1f} dB)\n')
    # normalisation: everything relative to the loud click, so the mic position doesn't matter
    ref = 'click150 -0dB'
    def rel(r, i):
        base = avg_db([v[i] for v in r.get(ref, [])])
        return {k: (avg_db([v[i] for v in vals]), base) for k, vals in r.items()}
    print(f'{"segment":<18}{"accelerometer, dB":^28}{"mic, dB (click = 0 dB)":^36}')
    print(f'{"":<18}{"A":>8}{"B":>8}{"B−A":>9}   {"A":>9}{"B":>9}{"B−A":>9}')
    order = sorted(set(ra) & set(rb), key=lambda s: (s.split()[0].rstrip('0123456789'), float(''.join(c for c in s.split()[0] if c.isdigit()) or 0), s))
    rows = []
    for key in order:
        ia = avg_db([v[0] for v in ra[key]])
        ib = avg_db([v[0] for v in rb[key]])
        ma_ = avg_db([v[1] for v in ra[key]])
        mb_ = avg_db([v[1] for v in rb[key]])
        refa = avg_db([v[1] for v in ra.get(ref, [])])
        refb = avg_db([v[1] for v in rb.get(ref, [])])
        fmt = lambda v: f'{v:8.1f}' if v is not None else '       —'
        d_imu = ib - ia if ia is not None and ib is not None else None
        rma = ma_ - refa if ma_ is not None and refa is not None else None
        rmb = mb_ - refb if mb_ is not None and refb is not None else None
        d_mic = rmb - rma if rma is not None and rmb is not None else None
        print(f'{key:<18}{fmt(ia)}{fmt(ib)}{fmt(d_imu)} {fmt(rma)} {fmt(rmb)} {fmt(d_mic)}')
        rows.append((key, ia, ib, d_imu, rma, rmb, d_mic))
    out = Path(B) / f'compare_vs_{Path(A).name}.csv'
    with open(out, 'w', newline='', encoding='utf-8') as f:
        w = csv.writer(f)
        w.writerow(['segment', 'imu_A_db', 'imu_B_db', 'imu_B_minus_A', 'mic_rel_A_db', 'mic_rel_B_db', 'mic_B_minus_A'])
        w.writerows(rows)
    print(f'\nTable: {out}')


if __name__ == '__main__':
    main()
