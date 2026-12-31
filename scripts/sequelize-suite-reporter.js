// Mocha reporter for Sequelize's unmodified upstream integration suite.
// It records every registered test, including those a failed hook never ran.
'use strict';

const fs = require('fs');
const path = require('path');

function errorDetails(error) {
  if (!error) return null;
  const detail = {};
  for (const [part, value] of [['error', error], ['parent', error.parent], ['original', error.original]]) {
    if (!value) continue;
    detail[part] = {};
    for (const key of ['name', 'message', 'code', 'errno', 'sqlState', 'sqlMessage', 'sql']) {
      if (value[key] !== undefined) detail[part][key] = String(value[key]);
    }
  }
  detail.stack = String(error.stack || error);
  return detail;
}

module.exports = class ComparisonReporter {
  constructor(runner) {
    const tests = [];
    const byTest = new Map();
    const hooks = [];
    const seen = new Map();
    const visit = suite => {
      for (const test of suite.tests) {
        const file = path.relative(process.cwd(), test.file || suite.file || '');
        const title = test.fullTitle();
        const base = `${file}\u0000${title}`;
        const ordinal = seen.get(base) || 0;
        seen.set(base, ordinal + 1);
        const record = { id: `${base}\u0000${ordinal}`, file, title, status: 'unrun' };
        tests.push(record);
        byTest.set(test, record);
      }
      for (const child of suite.suites) visit(child);
    };
    visit(runner.suite);

    let completed = 0;
    const mark = (test, status, error) => {
      const record = byTest.get(test);
      if (!record) {
        hooks.push({ title: test.fullTitle(), error: errorDetails(error) });
        return;
      }
      record.status = status;
      record.ms = test.duration || 0;
      if (error) record.error = errorDetails(error);
      if (status === 'pending') record.kind = test.fn ? 'runtime' : 'static';
      completed++;
      if (completed % 250 === 0) process.stderr.write(`Completed ${completed}/${tests.length} tests\n`);
    };
    runner.on('pass', test => mark(test, 'pass'));
    runner.on('pending', test => mark(test, 'pending'));
    runner.on('fail', (test, error) => mark(test, 'fail', error));
    runner.on('end', () => {
      fs.writeFileSync(process.env.NADB_SEQUELIZE_RESULT, JSON.stringify({ planned: tests.length, tests, hooks }, null, 2));
      process.stderr.write(`Recorded ${completed}/${tests.length} tests and ${hooks.length} hook errors\n`);
    });
  }
};
