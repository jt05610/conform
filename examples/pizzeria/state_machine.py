"""The state machine that does what a drawn net does: state_machine.py net.dot [state_machine.png]

A state is the number of tokens in every place (Reisig calls the result the marking graph). It starts with 1, 2 or 3
unused ids of each type. Links, values and deadlines are left out, and objects of one type are not told apart.
"""
from collections import Counter, defaultdict, deque
import re
import subprocess
import sys


def read(path):
    dot = open(path).read()
    nodes = re.findall(r'^ *"(\w+)" \[', dot, re.M)
    takes, puts = defaultdict(Counter), defaultdict(Counter)
    for a, b in re.findall(r'^ *"(\w+)" -> "(\w+)"', dot, re.M):
        if a[0] == 'a':
            puts[a][b] += 1
        else:
            takes[b][a] += 1
    return [n for n in nodes if n[0] != 'a'], [(takes[n], puts[n]) for n in nodes if n[0] == 'a']


def state_machine(places, steps, ids):
    at = {p: i for i, p in enumerate(places)}
    steps = [([(at[p], n) for p, n in takes.items()], [(at[p], n) for p, n in puts.items()]) for takes, puts in steps]
    first = tuple(ids if p[0] == 'n' else 0 for p in places)
    depth, arrows, todo = {first: 0}, [], deque([first])
    while todo:
        state = todo.popleft()
        for takes, puts in steps:
            if all(state[p] >= n for p, n in takes):
                after = list(state)
                for p, n in takes:
                    after[p] -= n
                for p, n in puts:
                    after[p] += n
                after = tuple(after)
                if after not in depth:
                    depth[after] = depth[state] + 1
                    todo.append(after)
                arrows.append((state, after))
    return depth, arrows


def picture(depth, arrows, path):
    number, last = {s: i for i, s in enumerate(depth)}, max(depth.values())
    out = ['graph g { graph [outputorder=edgesfirst, overlap=true, K=0.5, repulsiveforce=1.2, size=15, dpi=96];',
           'node [shape=point, width=0.07]; edge [penwidth=0.5, color="#33445560"];']
    for state, d in depth.items():
        color = '%.3f 0.85 0.8' % (0.62 * (1 - d / last))
        out.append(f'{number[state]} [color="{color}"];')
    out += [f'{number[a]} -- {number[b]};' for a, b in arrows]
    subprocess.run(['sfdp', '-Tpng', '-o', path], input='\n'.join(out + ['}']), text=True, check=True)


if __name__ == '__main__':
    places, steps = read(sys.argv[1])
    print(f'net: {len(places)} places, {len(steps)} steps')
    for ids in (1, 2, 3):
        depth, arrows = state_machine(places, steps, ids)
        print(f'state machine for {ids} of each type: {len(depth):,} states, {len(arrows):,} arrows')
        if ids == 2 and len(sys.argv) > 2:
            picture(depth, arrows, sys.argv[2])
