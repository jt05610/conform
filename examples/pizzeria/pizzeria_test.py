"""Runs the commands of README.md in order and compares what they print with the README. `--update` writes the output anew.

Also checks that the Level 4 animated SVG (animated.svg) matches a real run on `conform serve`.

Where the test cannot do what the reader does:
- `docker run` is not run. The test starts a Postgres of its own instead.
- `git clone` and the `pip install` in a new environment are not run. The test has the files and the packages.
- The addresses of the database, of Conform and of kitchen.py are replaced by free ones, in the commands and in kitchen.py,
  and put back in the output.
- `conform serve` and `kitchen.py` run in the background until the end.
- Event ids, times and the system's numbers for errors differ in each run, so any other one is as good.
- The section "With Temporal" is not run: it needs a Temporal server. Only its code is compared with temporal_kitchen.py.
- Conform delivers messages by itself a moment after a step, so a question about the history is asked until the answer is there.
"""
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import xml.etree.ElementTree as ET


SOURCE = Path(__file__).resolve().parent
UPDATE = '--update' in sys.argv
if UPDATE:
    sys.argv.remove('--update')
PATHS = ('CONFORM_TEST_BIN', 'CONFORM_TEST_PROTOC', 'CONFORM_TEST_CELCHECK', 'CONFORM_TEST_GRPCURL', 'CONFORM_TEST_OPTIONS',
         'CONFORM_TEST_WITH_POSTGRES', 'CONFORM_POSTGRES', 'CONFORM_POSTGRES_TEMPLATE', 'CONFORM_LEAN')
for key in PATHS:
    os.environ[key] = os.path.abspath(os.environ[key])

DATABASE = 'postgres://postgres:pizza@127.0.0.1:5432/postgres'
CONFORM, KITCHEN = '127.0.0.1:7400', '127.0.0.1:7500'
SERVERS = {'conform serve': 'conform serve', 'python3 kitchen.py': 'kitchen.py'}
CLONE = 'git clone https://github.com/jt05610/conform && cd conform/examples/pizzeria'
PACKAGES = 'python3 -m venv .venv && . .venv/bin/activate && pip install grpcio grpcio-tools'
TEMPORAL = '\n## With Temporal\n'
BAKED_STEPS = ['Restock', 'Order', 'AddTicket', 'TurnOn', 'Buy', 'Unpack', 'Toss', 'AddSauce', 'AddCheese', 'Bake', 'TakeOut', 'Plate']


def masked(output):
    output = re.sub(r'\b[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\b', 'ID', output)
    output = re.sub(r'\d{4}-\d\d-\d\dT[\d:.]+Z', 'TIME', output)
    return re.sub(r'os error \d+', 'os error N', output)


def free_address():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return f'127.0.0.1:{s.getsockname()[1]}'


class Server:
    """A command in the background."""

    def __init__(self, command, folder, env):
        self.log = open(folder / f'{time.monotonic_ns()}.log', 'w+')
        self.process = subprocess.Popen('exec ' + command, shell=True, cwd=folder, env=env,
                                        stdout=self.log, stderr=subprocess.STDOUT)
        self.seen = 0

    def new(self):
        return Path(self.log.name).read_text()[self.seen:]

    def take(self, enough):
        end = time.monotonic() + 90
        while not enough(self.new()) and time.monotonic() < end:
            time.sleep(0.05)
        output = self.new()
        self.seen += len(output)
        return output

    def stop(self):
        self.process.send_signal(signal.SIGINT)
        status = self.process.wait(timeout=30)
        self.log.close()
        return status


class Walkthrough:
    """A folder with the files of the example, and Conform installed as the installer does it."""

    def __init__(self, tmp):
        self.folder = Path(tmp) / 'pizzeria'
        self.folder.mkdir()
        self.servers = {}
        self.postgres = None
        self.addresses = {CONFORM: free_address(), KITCHEN: free_address()}
        installed = Path(tmp) / '.conform'
        for key, name in (('CONFORM_TEST_BIN', 'bin/conform'), ('CONFORM_TEST_PROTOC', 'bin/protoc'),
                          ('CONFORM_TEST_CELCHECK', 'bin/celcheck'), ('CONFORM_TEST_GRPCURL', 'bin/grpcurl'),
                          ('CONFORM_TEST_OPTIONS', 'proto/conform/options.proto')):
            (installed / name).parent.mkdir(parents=True, exist_ok=True)
            (installed / name).symlink_to(os.environ[key])
        (installed / 'bin/include').symlink_to(Path(os.environ['CONFORM_TEST_PROTOC']).parent / 'include')
        python = installed / 'bin/python3'
        python.write_text(f'#!/bin/sh\nexec "{sys.executable}" "$@"\n')
        python.chmod(0o755)
        self.env = dict(os.environ, HOME=tmp, PATH=f'{installed}/bin{os.pathsep}{os.environ["PATH"]}',
                        PYTHONPATH=os.pathsep.join(p for p in sys.path if p))
        self.env.pop('PYTHONSAFEPATH', None)
        for path in SOURCE.glob('*.proto'):
            shutil.copy(path, self.folder / path.name)
        for lvl in range(1, 6):
            dest = self.folder / 'levels' / str(lvl)
            dest.mkdir(parents=True, exist_ok=True)
            for path in (SOURCE / 'levels' / str(lvl)).glob('*.proto'):
                shutil.copy(path, dest / path.name)
        shutil.copy(SOURCE / 'state_machine.py', self.folder)
        (self.folder / 'kitchen.py').write_text(self.here((SOURCE / 'kitchen.py').read_text()))

    def here(self, text):
        for shown, used in self.addresses.items():
            text = text.replace(shown, used)
        return text

    def shown(self, text):
        for shown, used in self.addresses.items():
            text = text.replace(used, shown)
        return text

    def start_postgres(self):
        wait = 'echo "$CONFORM_ENGINE_PG_DSN"; exec sleep 3600'
        self.postgres = subprocess.Popen(['sh', os.environ['CONFORM_TEST_WITH_POSTGRES'], 'sh', '-c', wait],
                                         stdout=subprocess.PIPE, text=True)
        self.addresses[DATABASE] = self.postgres.stdout.readline().strip()

    def start(self, name, command):
        command = self.here(command)
        if name == 'conform serve':
            command += f' --listen {self.addresses[CONFORM]}'
        self.servers[name] = Server(command, self.folder, self.env)

    def run(self, command):
        result = subprocess.run(['sh', '-c', self.here(command)], cwd=self.folder, text=True, env=self.env,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=240)
        return self.shown(result.stdout), result.returncode

    def close(self):
        for server in self.servers.values():
            server.process.kill()
            server.process.wait(timeout=60)
            server.log.close()
        if self.postgres:
            self.postgres.terminate()
            self.postgres.wait(timeout=60)
            self.postgres.stdout.close()


class ReadmeTest(unittest.TestCase):
    maxDiff = None

    def test_commands(self):
        readme_path = SOURCE / 'README.md'
        readme = readme_path.read_text()
        model = (SOURCE / 'levels/3/kitchen.proto').read_text()
        snippets = re.findall(r'```proto\n(.*?)\n```', readme, re.S)
        self.assertEqual(len(snippets), 1, 'README must show the Bake action')
        self.assertIn(snippets[0], model)
        with tempfile.TemporaryDirectory() as tmp:
            walk = Walkthrough(tmp)
            self.addCleanup(walk.close)
            updates = self.walk(walk, readme.partition(TEMPORAL)[0])
        for start, end, replacement in reversed(updates):
            readme = readme[:start] + replacement + readme[end:]
        if UPDATE:
            readme_path.write_text(readme)

    @unittest.skipIf(UPDATE, 'update writes only the output of commands')
    def test_temporal_code_is_that_of_the_script(self):
        section = (SOURCE / 'README.md').read_text().partition(TEMPORAL)[2]
        (code,) = re.findall(r'```python\n(.*?)\n```', section, re.S)
        script = (SOURCE / 'temporal_kitchen.py').read_text()
        compile(script, 'temporal_kitchen.py', 'exec')
        self.assertIn(code, script)

    def walk(self, walk, readme):
        updates, results, notices = [], [], []
        blocks = list(re.finditer(r'```sh\n(.*?)\n```', readme, re.S))
        self.assertTrue(blocks, 'README has no shell commands')
        commands = [block.group(1) for block in blocks]
        self.assertEqual(commands[0], CLONE, 'a reader gets the files of the example first')
        self.assertIn(PACKAGES, commands)

        def compare(start, end, output, what):
            print(f'$ {what}\n{output}')
            if masked(readme[start:end]) == masked(output):
                return
            if UPDATE:
                updates.append((start, end, output))
            else:
                self.assertMultiLineEqual(masked(readme[start:end]), masked(output), what)

        for block, following in zip(blocks, blocks[1:] + [None]):
            command = block.group(1)
            after = (block.end(), following.start() if following else len(readme))
            started = next((name for start, name in SERVERS.items() if command.startswith(start)), None)
            said = list(re.compile(r'(?:`(conform serve|kitchen\.py)` prints:\n\n)?```text\n(.*?)```',
                                   re.S).finditer(readme, *after))
            own = [s for s in said if not s.group(1)]
            if command.startswith('docker run'):
                self.assertEqual(own, [])
                walk.start_postgres()
            elif command in (CLONE, PACKAGES):
                self.assertEqual(own, [])
            else:
                self.assertEqual(len(own), 1, f'one text block must show what this prints: {command}')
            if started:
                walk.start(started, command)
            elif own:
                shown = own[0].group(2)
                end = time.monotonic() + (30 if 'grep \'"step"\'' in command else 0)
                while True:
                    output, status = walk.run(command)
                    if time.monotonic() >= end or masked(output) == masked(shown):
                        break
                    time.sleep(0.2)
                exits = re.search(r'It exits with status (\d+)', readme[slice(*after)])
                if output.startswith('ERROR:'):
                    self.assertNotEqual(status, 0, command)
                else:
                    self.assertEqual(status, int(exits.group(1)) if exits else 0, f'{command}\n{output}')
                results.append((command, output))
                compare(*own[0].span(2), output, command)
            for item in said:
                name = item.group(1) or started
                if name:
                    expected = masked(item.group(2))
                    output = walk.shown(walk.servers[name].take(lambda new: new and masked(walk.shown(new)) == expected))
                    if name == 'kitchen.py':
                        notices += output.splitlines()
                    compare(*item.span(2), output, name)
        for name, server in walk.servers.items():
            status, rest = server.stop(), server.new()
            self.assertEqual(status, 0, f'{name}\n{rest}')
            self.assertIn(rest, ('', 'conform: stopping\n'), f'{name} printed more than the README shows')

        proofs = [output for command, output in results if command.startswith('conform prove')]
        self.assertEqual(len(proofs), 7, proofs)
        for i in (0, 1, 2, 4, 5, 6):
            self.assertIn('is proved.', proofs[i], proofs[i])
        self.assertIn('pizzeria.proto is not proved.', proofs[3])
        self.assertIn('rpc Bake puts `oven`', proofs[3])
        refused = [command for command, output in results if 'ERROR:' in output]
        self.assertEqual(len(refused), 2, refused)
        self.assertTrue(any('shop.Shop/Order' in c for c in refused), refused)
        self.assertTrue(any('store.Store/Buy' in c for c in refused), refused)
        steps = [re.findall(r'"step": "(\w+)"', output) for command, output in results
                 if 'conform.v1.History' in command and 'grep' in command]
        self.assertEqual(steps[0], BAKED_STEPS)
        self.assertEqual(notices, ['kitchen is ready', 'baked pizza-1 in oven1'])
        return updates

    @unittest.skipIf(UPDATE, 'animation check runs on its own')
    def test_animated_run_matches_real_server(self):
        spec = importlib.util.spec_from_file_location('animate', SOURCE / 'animate.py')
        animate = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(animate)
        expected_steps = [call.split('(', 1)[0] for call, refused, _, _ in animate.RUN if not refused]
        refusals = [(call.split('(', 1)[0], refused) for call, refused, _, _ in animate.RUN if refused]
        self.assertEqual(len(refusals), 1, refusals)
        self.assertEqual(refusals[0][0], 'AddCheese', refusals)
        with tempfile.TemporaryDirectory() as tmp:
            generated = Path(tmp) / 'animated.svg'
            res = subprocess.run(
                [sys.executable, str(SOURCE / 'animate.py'), str(SOURCE / 'levels/4/net.svg'), str(generated)],
                text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            )
            self.assertEqual(res.returncode, 0, res.stdout)
            ET.parse(generated)
            self.assertEqual(generated.read_text(), (SOURCE / 'animated.svg').read_text())
            walk = Walkthrough(tmp)
            self.addCleanup(walk.close)
            walk.start_postgres()
            out, code = walk.run('conform prove levels/4/pizzeria.proto')
            self.assertEqual(code, 0, out)
            walk.start('conform serve', f'conform serve levels/4/pizzeria.conform --db {DATABASE}')
            deadline = time.monotonic() + 30
            while True:
                out, code = walk.run('grpcurl -plaintext -d \'{"bag_id": "bag"}\' 127.0.0.1:7400 store.Store/Restock')
                if code == 0 or time.monotonic() >= deadline:
                    break
                time.sleep(0.2)
            self.assertEqual(code, 0, out)

            def call(rpc, body):
                out, code = walk.run(f'grpcurl -plaintext -d \'{json.dumps(body)}\' 127.0.0.1:7400 {rpc}')
                self.assertEqual(code, 0, f'{rpc}: {out}')
                return out

            def wait_event(step):
                end = time.monotonic() + 30
                while time.monotonic() < end:
                    out, code = walk.run('grpcurl -plaintext 127.0.0.1:7400 conform.v1.History/Events')
                    if code == 0:
                        events = json.loads(out).get('events', [])
                        found = [e for e in events if e['step'] == step]
                        if found:
                            return {o['arc']: o['id'] for o in found[0]['objects']}, events
                    time.sleep(0.2)
                self.fail(f'timed out waiting for {step}')

            call('store.Store/Buy', {'bag_id': 'bag'})
            unpack, _ = wait_event('Unpack')
            call('shop.Shop/Order', {'customer_id': 'ann'})
            add_ticket, _ = wait_event('AddTicket')
            call('kitchen.Kitchen/Toss', {'ticket_id': add_ticket['ticket'],
                                          'dough_id': unpack['dough'], 'pizza_id': 'pizza'})
            refused, code = walk.run(
                f'grpcurl -plaintext -d \'{json.dumps({"cheese_id": unpack["cheese"], "pizza_id": "pizza"})}\' '
                '127.0.0.1:7400 kitchen.Kitchen/AddCheese'
            )
            self.assertNotEqual(code, 0, refused)
            self.assertIn(refusals[0][1], refused)
            call('kitchen.Kitchen/AddSauce', {'sauce_id': unpack['sauce'], 'pizza_id': 'pizza'})
            call('kitchen.Kitchen/AddCheese', {'cheese_id': unpack['cheese'], 'pizza_id': 'pizza'})
            call('kitchen.Kitchen/TurnOn', {'oven_id': 'oven'})
            call('kitchen.Kitchen/Bake', {'pizza_id': 'pizza', 'oven_id': 'oven'})
            call('kitchen.Kitchen/TakeOut', {'pizza_id': 'pizza', 'oven_id': 'oven'})
            plate, events = wait_event('Plate')
            call('shop.Shop/Eat', {'customer_id': 'ann', 'meal_id': plate['meal']})
            _, events = wait_event('Eat')
            self.assertEqual([e['step'] for e in events], expected_steps)

    # test_front_page will be re-enabled once the owner updates the root README.md in Step 3.

    @unittest.skipIf(UPDATE, 'update runs the walkthrough once')
    def test_update_repairs_stale_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            shutil.copy(SOURCE / 'pizzeria_test.py', folder)
            shutil.copy(SOURCE / 'README.md', folder)
            shutil.copy(SOURCE / 'kitchen.py', folder)
            shutil.copy(SOURCE / 'state_machine.py', folder)
            shutil.copy(SOURCE / 'animated.svg', folder)
            for path in SOURCE.glob('*.proto'):
                shutil.copy(path, folder / path.name)
            for lvl in range(1, 6):
                shutil.copytree(SOURCE / 'levels' / str(lvl), folder / 'levels' / str(lvl))
            readme = folder / 'README.md'
            original = readme.read_text()
            output = re.search(r'```text\n(.*?)```', original, re.S)
            self.assertIsNotNone(output)
            expected = output.group(1)
            self.assertTrue(expected)
            stale = original[:output.start(1)] + 'stale output\n' + original[output.end(1):]
            readme.write_text(stale)
            env = dict(os.environ, PYTHONPATH=os.pathsep.join(p for p in sys.path if p))
            run = [sys.executable, str(folder / 'pizzeria_test.py')]
            failed = subprocess.run(run + ['ReadmeTest.test_commands'], text=True,
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env)
            self.assertNotEqual(failed.returncode, 0, failed.stdout)
            self.assertIn('- stale output', failed.stdout)
            self.assertIn('+ ' + expected.splitlines()[0], failed.stdout)
            updated = subprocess.run(run + ['--update'], text=True,
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env)
            self.assertEqual(updated.returncode, 0, updated.stdout)
            self.assertEqual(readme.read_text(), original)


if __name__ == '__main__':
    unittest.main()
