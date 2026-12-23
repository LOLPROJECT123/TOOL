import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { beginsWith, cutTaken, takeBack } from './words.ts';

describe('words a send or a queue has just taken are cut as they are', () => {
  it('cuts them with more typed straight behind', () => {
    assert.equal(cutTaken('hellohow are you', 'hello'), 'how are you');
  });

  it('cuts them before a space or a line break, or alone', () => {
    assert.equal(cutTaken('hello how are you', 'hello'), 'how are you');
    assert.equal(cutTaken('hello\nhow are you', 'hello'), 'how are you');
    assert.equal(cutTaken('hello', 'hello'), '');
  });

  it('leaves a box that no longer starts with them', () => {
    assert.equal(cutTaken('how are you', 'hello'), 'how are you');
  });
});

describe('when it was not known whether words arrived, only whole words match', () => {
  it('leaves a longer word that starts the same way', () => {
    assert.equal(takeBack('okay, next: the rent', 'ok'), 'okay, next: the rent');
    assert.equal(takeBack('pay Qs now', 'pay Q'), 'pay Qs now');
    assert.equal(beginsWith('okay, next: the rent', 'ok'), false);
  });

  it('matches the words alone, or followed by a space or a line break', () => {
    assert.equal(takeBack('ok', 'ok'), '');
    assert.equal(takeBack('ok and the rent', 'ok'), 'and the rent');
    assert.equal(takeBack('ok\nand the rent', 'ok'), 'and the rent');
    assert.equal(takeBack('pay Q more', 'pay Q '), 'more');
    assert.equal(beginsWith('ok', 'ok'), true);
    assert.equal(beginsWith('ok and the rent', 'ok'), true);
  });
});
