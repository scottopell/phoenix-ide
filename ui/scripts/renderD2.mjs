import { readFileSync } from 'node:fs';
import { D2 } from '@terrastruct/d2';

const fonts = new URL('../../docs/architecture/fonts/', import.meta.url);
// The worker JSON-serializes options; Go's []byte fields require base64 strings.
const font = (name) => readFileSync(new URL(name, fonts)).toString('base64');
const fontOptions = {
  fontRegular: font('IBMPlexSans-Regular.ttf'),
  fontSemibold: font('IBMPlexSans-SemiBold.ttf'),
  fontBold: font('IBMPlexSans-Bold.ttf'),
  fontItalic: font('IBMPlexSans-Italic.ttf'),
};
const renderOptions = { pad: 32, scale: 1, noXMLTag: true };

// D2's Node API keeps a worker alive and exposes no disposal method.
// A short-lived build subprocess bounds its lifetime on success and failure.
try {
  const compiler = new D2();
  const compiled = await compiler.compile(readFileSync(0, 'utf8'), { layout: 'elk', ...fontOptions, ...renderOptions });
  const svg = await compiler.render(compiled.diagram, { ...compiled.renderOptions, ...renderOptions });
  // D2 0.1.33 hard-codes link affordance colors outside its theme overrides.
  const monochrome = svg
    .replaceAll('fill: blue;', 'fill: #181818;')
    .replaceAll('fill: purple;', 'fill: #181818;')
    .replaceAll('stroke="#DEE1EB"', 'stroke="#cccccc"')
    .replaceAll('stroke="#2E3346"', 'stroke="#333333"');
  process.stdout.write(monochrome, () => process.exit(0));
} catch (error) {
  console.error(error instanceof Error ? error.message : error);
  process.exit(1);
}
