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

const costHelpers = source.split('// BEGIN COST COVERAGE HELPERS')[1]?.split('// END COST COVERAGE HELPERS')[0];
assert.ok(costHelpers);
vm.runInContext(`${costHelpers}\nglobalThis.costSummary = costSummary;`, context);
const summarize = (trials) => JSON.parse(JSON.stringify(context.costSummary(trials)));
assert.deepEqual(summarize([]), {reported:null, priced:0, total:0, complete:false});
assert.deepEqual(summarize([{cost_usd:0}]), {reported:0, priced:1, total:1, complete:true});
assert.deepEqual(summarize([{cost_usd:2, cost_reported_usd:2}, {cost_usd:null, cost_reported_usd:3}, {}]),
  {reported:5, priced:1, total:3, complete:false});
assert.deepEqual(summarize([{}]), {reported:null, priced:0, total:1, complete:false});
console.log('Viewer cost coverage checks passed');

const issueHelpers = source.split('// BEGIN RUN ISSUE HELPERS')[1]?.split('// END RUN ISSUE HELPERS')[0];
assert.ok(issueHelpers);
vm.runInContext(`const esc = (s) => String(s).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));\n${issueHelpers}\nglobalThis.issues = {runIssue, exceptionBadge, runIssueNotice, exceptionDiagnostics};`, context);
const {runIssue, exceptionBadge, runIssueNotice, exceptionDiagnostics} = context.issues;
const interrupted = {graded:true, exception:{type:'ApiRateLimitError', message:'export PATH=SECRET_COMMAND; <script>unsafe()</script> Provider said: HTTP 429: temporarily at capacity upstream'}};
assert.equal(runIssue(interrupted).label, 'Provider capacity limit');
for (const html of [exceptionBadge(interrupted), runIssueNotice(interrupted, '#/report')]) {
  assert.ok(!html.includes('SECRET_COMMAND'));
  assert.ok(!html.includes('ApiRateLimitError'));
  assert.ok(!html.includes('<script>'));
  assert.ok(html.includes('saved strategy was graded'));
}
assert.match(runIssueNotice({...interrupted, graded:false}, '#/report'), /No completed grade/);
assert.equal(runIssue({}), null);
assert.equal(runIssueNotice({}, '#/report'), '');
assert.equal(runIssue({exception:{type:'AgentTimeoutError'}}).label, 'Agent time limit');
assert.equal(runIssue({exception:{type:'VerifierTimeoutError'}}).label, 'Grading time limit');
assert.equal(runIssue({exception:{type:'Unknown<script>',message:'sensitive'}}).label, 'Run interrupted');
assert.equal(runIssue({exception:{type:'ApiRateLimitError',message:'HTTP 429'}}).label, 'Provider request limit');
const diagnostic = exceptionDiagnostics({exception_message:'<script>unsafe()</script>' + 'x'.repeat(20000)});
assert.ok(!diagnostic.includes('<script>'));
assert.ok(!diagnostic.includes('<details open'));
assert.ok(diagnostic.includes('&lt;script&gt;'));
assert.ok(diagnostic.includes('Display truncated'));
assert.ok(diagnostic.length < 17000);
assert.ok(!source.includes('esc(t.exception.message)'), 'raw exceptions never appear in banners or tooltips');
console.log('Viewer interruption disclosure checks passed');

const versionHelpers = source.split('// BEGIN RELEASE LABEL HELPERS')[1]?.split('// END RELEASE LABEL HELPERS')[0];
assert.ok(versionHelpers);
vm.runInContext(`${versionHelpers}\nglobalThis.renamedReleaseHash = renamedReleaseHash;`, context);
assert.equal(context.renamedReleaseHash('#/@17.0.0/task/a?run=1'), '#/@0.17.0/task/a?run=1');
assert.equal(context.renamedReleaseHash('#/@17.0.0'), '#/@0.17.0');
assert.equal(context.renamedReleaseHash('#/@17.0.0?run=1'), '#/@0.17.0?run=1');
assert.equal(context.renamedReleaseHash('#/@17.0.0.1/'), '#/@17.0.0.1/');
assert.equal(context.renamedReleaseHash('#/@0.14.0/'), '#/@0.14.0/');
assert.equal(context.renamedReleaseHash('#/'), '#/');
console.log('Viewer release label checks passed');
