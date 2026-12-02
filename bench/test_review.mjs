// Exercise the viewer's actual score helpers against saved report generations.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const source = fs.readFileSync(new URL('../crates/cli/src/review.html', import.meta.url), 'utf8');
const helpers = source.split('// BEGIN RECORDED SCORE HELPERS')[1]?.split('// END RECORDED SCORE HELPERS')[0];
assert.ok(helpers, 'the viewer exposes its pure score helpers');
const definitions = ['isNum', 'fix', 'mean'].map((name) => {
  const line = source.split('\n').find((line) => line.startsWith(`const ${name} =`));
  assert.ok(line, name);
  return line;
});
const context = vm.createContext({});
vm.runInContext(`${definitions.join('\n')}\n${helpers}\nglobalThis.scores = {scoreOf, meanScore};`, context);
const {scoreOf, meanScore} = context.scores;
const archived = {headline: 'v1', skill: 3.2, reward: 0.4};
assert.equal(scoreOf(archived), 3.2);
assert.equal(meanScore([archived]), 3.2, 'historical ratios must not be clamped');
assert.equal(scoreOf({headline: 'v1', skill: 0}), 0);
assert.equal(scoreOf({headline: 'v2', reward: 0.75}), 0.75);
assert.equal(scoreOf({headline: 'unknown', skill: 3.2}), null);
assert.equal(meanScore([{headline: 'headline', raw: -1}, {headline: 'headline', raw: 0.6}]), 0);
assert.equal(meanScore([archived, {headline: 'headline', raw: 0.6}]), null, 'different scales cannot be averaged');
console.log('Viewer compatibility checks passed');
