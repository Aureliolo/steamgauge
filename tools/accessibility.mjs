// axe-core finds what a screen reader, a keyboard or weak eyes would hit on a page, against WCAG 2.2 A and AA.
// It is injected through the DevTools protocol, not a script tag, so the page's content security policy stays as shipped.
import { readFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const AXE = join(dirname(fileURLToPath(import.meta.url)), 'node_modules', 'axe-core', 'axe.min.js');

const RULES = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];

let source = null;

// Every rule `where` breaks, one line each. `evaluate` is the connection's, which awaits and returns by value.
export async function audit(evaluate, where) {
  if (source === null) {
    try {
      source = await readFile(AXE, 'utf8');
    } catch (error) {
      throw new Error(`${AXE} is missing: run \`npm ci\` in tools/`, { cause: error });
    }
  }
  const present = await evaluate("typeof window.axe === 'object'");
  if (present.result?.result?.value !== true) {
    await evaluate(source);
  }
  const found = await evaluate(`axe.run(document, {
    runOnly: { type: 'tag', values: ${JSON.stringify(RULES)} },
    resultTypes: ['violations'],
  }).then(function (results) {
    return results.violations.map(function (rule) {
      var at = rule.nodes.slice(0, 3).map(function (node) { return node.target.join(' '); });
      var more = rule.nodes.length > 3 ? ' and ' + (rule.nodes.length - 3) + ' more' : '';
      return rule.help + ' (' + rule.id + ', ' + rule.impact + '): ' + at.join(', ') + more;
    });
  })`);
  if (found.result?.exceptionDetails) {
    const thrown = found.result.exceptionDetails;
    return [
      `${where}: the accessibility check threw: ${thrown.exception?.description ?? thrown.text}`,
    ];
  }
  return (found.result?.result?.value ?? []).map((line) => `${where}: ${line}`);
}
