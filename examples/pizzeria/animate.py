"""Moves the tokens of a real Level 4 run through levels/4/net.svg: animate.py levels/4/net.svg animated.svg"""
import re
import sys
import xml.etree.ElementTree as ET

INK = {
    'customer': '#1f5fbf',
    'meal': '#a13232',
    'ticket': '#23733c',
    'dough': '#80539b',
    'sauce': '#946000',
    'cheese': '#006d75',
    'oven': '#1f5fbf',
    'pizza': '#a13232',
    'bag': '#23733c',
    'message': '#222222',
    'together': '#222222',
}
TOKENS = {
    'bag': 'bag',
    'BagSold': 'message',
    'dough': 'dough',
    'sauce': 'sauce',
    'cheese': 'cheese',
    'ann': 'customer',
    'Ordered': 'message',
    'ticket': 'ticket',
    'pizza': 'pizza',
    'oven': 'oven',
    'pizza, oven': 'together',
    'PizzaBaked': 'message',
    'meal': 'meal',
}
# Exact sequence verified against the real server by pizzeria_test.py (test_animated_run_matches_real_server).
# (call label, refusal reason or '', action node id, {token: (from_node, to_node)})
RUN = [
    ('Restock(bag)', '', 'a12', {'bag': ('n8', 'p8_0')}),
    ('Buy(bag)', '', 'a13', {'bag': ('p8_0', 'p8_1'), 'BagSold': (None, 'm0')}),
    ('Unpack', '', 'a4', {'BagSold': ('m0', None), 'dough': (None, 'p3_0'), 'sauce': (None, 'p4_0'), 'cheese': (None, 'p5_0')}),
    ('Order(ann)', '', 'a0', {'ann': ('n0', 'p0_0'), 'Ordered': (None, 'm1')}),
    ('AddTicket', '', 'a3', {'Ordered': ('m1', None), 'ticket': (None, 'p2_0')}),
    ('Toss(ticket, dough, pizza)', '', 'a5', {'ticket': ('p2_0', 'p2_1'), 'dough': ('p3_0', 'p3_1'), 'pizza': ('n7', 'p7_0')}),
    ('AddCheese(cheese, pizza)', 'pizza is tossed, not sauced', 'a7', {'cheese': ('p5_0', None)}),
    ('AddSauce(sauce, pizza)', '', 'a6', {'sauce': ('p4_0', 'p4_1'), 'pizza': ('p7_0', 'p7_1')}),
    ('AddCheese(cheese, pizza)', '', 'a7', {'cheese': ('p5_0', 'p5_1'), 'pizza': ('p7_1', 'p7_2')}),
    ('TurnOn(oven)', '', 'a8', {'oven': ('n6', 'p6_0')}),
    ('Bake(pizza, oven)', '', 'a9', {'pizza': ('p7_2', None), 'oven': ('p6_0', None), 'pizza, oven': (None, 'v0')}),
    ('TakeOut(pizza, oven)', '', 'a10', {'pizza, oven': ('v0', None), 'pizza': (None, 'p7_3'), 'oven': (None, 'p6_0'), 'PizzaBaked': (None, 'm2')}),
    ('Plate', '', 'a1', {'PizzaBaked': ('m2', None), 'meal': (None, 'p1_0')}),
    ('Eat(ann, meal)', '', 'a2', {'ann': ('p0_0', 'p0_1'), 'meal': ('p1_0', 'p1_1')}),
]
LEG, REST, HOLD, TOP = 0.8, 0.5, 2.5, 50
STEP = 2 * LEG + REST
TOTAL = STEP * len(RUN) + HOLD

def rest(nodes, place):
    x, y, r, _ = nodes[place]
    return x, y + r + (10 if place[0] == 'm' else 0)


def along(line, t):
    t = t * t * (3 - 2 * t)
    parts = [((a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2) ** 0.5 for a, b in zip(line, line[1:])]
    left = t * sum(parts)
    for a, b, d in zip(line, line[1:], parts):
        if left <= d and d:
            return tuple(a[j] + (b[j] - a[j]) * left / d for j in (0, 1))
        left -= d
    return line[-1]


def track(nodes, edges, token):
    start = next((f for *_, m in RUN for k, (f, _) in m.items() if k == token and f and f[0] == 'n'), None)
    out, here, shown = [], rest(nodes, start) if start else (0, 0), False
    for i, (_, refused, action, moves) in enumerate(RUN):
        t0 = i * STEP
        out.append((t0, *here, shown))
        if token not in moves:
            continue
        src, dst = moves[token]
        box = nodes[action][:2]
        if src:
            into = [here, *edges[f'{src}->{action}'], box]
            for k in range(13):
                out.append((t0 + 0.001 + LEG * k / 12, *along(into, k / 12), True))
            here, shown = box, True
            if refused:
                back = into[::-1]
                for k in range(13):
                    out.append((t0 + LEG + 0.25 + LEG * k / 12, *along(back, k / 12), True))
                here = back[-1]
                continue
        if dst:
            on = [box, *edges[f'{action}->{dst}'], rest(nodes, dst)]
            for k in range(13):
                out.append((t0 + LEG + 0.002 + LEG * k / 12, *along(on, k / 12), True))
            here, shown = on[-1], True
        else:
            out.append((t0 + LEG + 0.002, *here, False))
            shown = False
    out.append((TOTAL, *here, shown))
    return out


def times(ts):
    return ';'.join(f'{t / TOTAL:.5f}' for t in ts)


def anim(attr, ts, vs, mode='discrete'):
    return f'<animate attributeName="{attr}" dur="{TOTAL:.1f}s" repeatCount="indefinite" calcMode="{mode}" keyTimes="{times(ts)}" values="{";".join(vs)}"/>'


def window(t0, t1):
    if t0 and t1 < TOTAL:
        return [0, t0, t1, TOTAL], ['0', '1', '0', '0']
    if t0:
        return [0, t0, TOTAL], ['0', '1', '1']
    return [0, t1, TOTAL], ['1', '0', '0']


def overlay(nodes, edges):
    out, words = [], []
    for i, (call, refused, action, _) in enumerate(RUN):
        x0, y0, x1, y1 = nodes[action][3]
        stroke = '#d11' if refused else '#f5a800'
        ts, vs = window(i * STEP + LEG - 0.1, i * STEP + LEG + 0.4)
        out.append(f'<rect x="{x0 - 4}" y="{y0 - 4}" width="{x1 - x0 + 8}" height="{y1 - y0 + 8}" rx="5" fill="none" stroke="{stroke}" stroke-width="4" opacity="0">{anim("opacity", ts, vs)}</rect>')
        ts, vs = window(i * STEP, (i + 1) * STEP if i + 1 < len(RUN) else TOTAL)
        words.append(f'<text x="12" y="20" font-family="Menlo,Consolas,monospace" font-size="16" fill="#222" opacity="0">{call}{anim("opacity", ts, vs)}</text>')
        if refused:
            ts, vs = window(i * STEP + LEG, (i + 1) * STEP)
            words.append(f'<text x="12" y="42" font-family="Menlo,Consolas,monospace" font-size="16" fill="#d11" opacity="0">{refused}{anim("opacity", ts, vs)}</text>')
    for token, kind in TOKENS.items():
        tr = track(nodes, edges, token)
        w = 6.4 * len(token) + 11
        ts = [t for t, *_ in tr]
        move = f'<animateTransform attributeName="transform" type="translate" dur="{TOTAL:.1f}s" repeatCount="indefinite" keyTimes="{times(ts)}" values="{";".join(f"{x:.1f} {y:.1f}" for _, x, y, _ in tr)}"/>'
        vis = anim('opacity', ts, ['1' if s else '0' for *_, s in tr])
        out.append(f'<g opacity="0"><rect x="{-w / 2}" y="-7.5" width="{w}" height="15" rx="7.5" fill="{INK[kind]}" stroke="white" stroke-width="1.5"/><text y="3.6" text-anchor="middle" font-family="Menlo,Consolas,monospace" font-size="10.5" fill="white">{token}</text>{move}{vis}</g>')
    return '\n'.join(out), '\n'.join(words)


def render(source_path, out_path):
    source = open(source_path).read()
    w, h = map(float, re.search(r'viewBox="0.00 0.00 ([\d.]+) ([\d.]+)"', source).groups())
    shift = tuple(map(float, re.search(r'translate\(([-\d.]+) ([-\d.]+)\)', source).groups()))
    ns = '{http://www.w3.org/2000/svg}'
    nodes, edges = {}, {}
    for g in ET.fromstring(source).iter(ns + 'g'):
        title = g.findtext(ns + 'title')
        if g.get('class') == 'node':
            e, p = g.find(ns + 'ellipse'), g.find(ns + 'polygon')
            if e is not None:
                nodes[title] = (float(e.get('cx')), float(e.get('cy')), float(e.get('ry')), None)
            else:
                xy = [tuple(map(float, q.split(','))) for q in p.get('points').split()]
                xs, ys = [x for x, _ in xy], [y for _, y in xy]
                nodes[title] = ((min(xs) + max(xs)) / 2, (min(ys) + max(ys)) / 2, 0, (min(xs), min(ys), max(xs), max(ys)))
        elif g.get('class') == 'edge':
            n = [float(v) for v in re.findall(r'-?[\d.]+', g.find(ns + 'path').get('d'))]
            pts = list(zip(n[::2], n[1::2]))
            line = [pts[0]]
            for i in range(1, len(pts), 3):
                a, (b, c, d) = pts[i - 1], pts[i:i + 3]
                for k in range(1, 9):
                    t = k / 8
                    wt = ((1 - t) ** 3, 3 * t * (1 - t) ** 2, 3 * t * t * (1 - t), t ** 3)
                    line.append(tuple(sum(q * p[j] for q, p in zip(wt, (a, b, c, d))) for j in (0, 1)))
            edges[title] = line
    moving, words = overlay(nodes, edges)
    net = source[source.index('<g id="graph0"'):source.rindex('</g>')]
    net = re.sub(r' transform="[^"]*"', f' transform="translate({shift[0]} {shift[1] + TOP})"', net, count=1)
    net = re.sub(r'<polygon fill="white" stroke="none"[^>]*/>', '', net, count=1)
    svg = f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h + TOP}" width="{w}" height="{h + TOP}">
<rect width="100%" height="100%" fill="white"/>
{net}{moving}
</g>
{words}
</svg>
'''
    ET.fromstring(svg)
    open(out_path, 'w').write(svg)
    print(f'Wrote {out_path} ({TOTAL:.1f} s)')


if __name__ == '__main__':
    render(sys.argv[1], sys.argv[2])
