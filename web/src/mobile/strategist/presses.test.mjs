import assert from 'node:assert/strict';
import { it } from 'node:test';
import '../shell/testing/screenStand.mjs';

const press = await import('./presses.ts');

it('never drops a start for its age while it is on its way', () => {
  press.forgetPresses();
  press.begin('a', false);
  press.markSent('a');
  performance.now = () => 1e12;
  press.expire('a');
  assert.equal(press.allPresses().length, 1);
});

it('leaves the other press on its way, however one ends', () => {
  const ends = {
    settle: [(id) => press.settle(id), []],
    found: [(id) => press.found(id), []],
    lose: [(id) => press.lose(id), [['a', 'unknown']]],
    refuse: [(id) => press.refuse(id, 'No.'), [['a', 'refused']]],
  };
  for (const [name, [end, left]] of Object.entries(ends)) {
    press.forgetPresses();
    press.begin('a', false);
    press.begin('b', true);
    press.markSent('a');
    press.markSent('b');
    end('a');
    assert.deepEqual(
      press.allPresses().map((p) => [p.id, p.state]),
      [...left, ['b', 'sending']],
      name,
    );
  }
});
