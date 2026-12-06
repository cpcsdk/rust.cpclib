// The gutter sync's decisions, without VS Code: `npm test` (node --test).
import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
    breakpointEditArguments, conditionToTell, DotConditions, normalizedCondition,
} from '../commands/breakpointConditions';

test('a condition is trimmed, and an empty one is none', () => {
    assert.equal(normalizedCondition('  A = 5 '), 'A = 5');
    assert.equal(normalizedCondition('   '), null);
    assert.equal(normalizedCondition(undefined), null);
});

test('a new dot tells its condition, and nothing when it has none', () => {
    assert.equal(conditionToTell(true, 'A = 5', undefined), 'A = 5');
    // a dot without one, on a directive with a condition (or a commented one
    // brought back): the directive keeps its own
    assert.equal(conditionToTell(true, null, undefined), undefined);
});

test('a dot changed tells its condition only when it changed', () => {
    assert.equal(conditionToTell(true, 'A = 6', 'A = 5'), 'A = 6');
    assert.equal(conditionToTell(true, null, 'A = 5'), null, 'cleared: taken off the directive');
    // enabled again, given a hit count...: the condition typed in the source stays
    assert.equal(conditionToTell(true, 'A = 5', 'A = 5'), undefined);
    assert.equal(conditionToTell(true, null, null), undefined);
});

test('a dot removed tells no condition', () => {
    assert.equal(conditionToTell(false, 'A = 5', 'A = 5'), undefined);
});

test('the edit carries a condition only when there is one to tell', () => {
    assert.deepEqual(breakpointEditArguments('file:///a.asm', 3, true, undefined), ['file:///a.asm', 3, true]);
    assert.deepEqual(breakpointEditArguments('file:///a.asm', 3, true, null), ['file:///a.asm', 3, true, null]);
    assert.deepEqual(breakpointEditArguments('file:///a.asm', 3, true, 'A = 5'), ['file:///a.asm', 3, true, 'A = 5']);
});

test('what was known before a change is what the change is compared with', () => {
    const dots = new DotConditions();
    dots.seed([{ id: 'kept', condition: 'A = 1' }]);
    // a new dot, and the kept one's condition cleared
    let before = dots.apply({
        added: [{ id: 'new', condition: null }], changed: [{ id: 'kept', condition: null }], removed: [],
    });
    assert.equal(before.get('new'), undefined);
    assert.equal(conditionToTell(true, null, before.get('new')), undefined);
    assert.equal(conditionToTell(true, null, before.get('kept')), null, 'its clearing reaches the source');
    // touched again without a change: nothing to tell
    before = dots.apply({ added: [], changed: [{ id: 'kept', condition: null }], removed: [] });
    assert.equal(conditionToTell(true, null, before.get('kept')), undefined);
    // removed, then a dot with the same id would be new again
    dots.apply({ added: [], changed: [], removed: [{ id: 'kept', condition: null }] });
    before = dots.apply({ added: [{ id: 'kept', condition: 'B = 2' }], changed: [], removed: [] });
    assert.equal(before.get('kept'), undefined);
});
