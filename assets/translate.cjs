// Run the locally installed Firefox EN→RU worker once per batch.
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const dir = process.argv[2];
const read = name => fs.readFileSync(path.join(dir, name));
const bytes = name => Uint8Array.from(read(name)).buffer;
const runtime = vm.createContext({
  self: {location: {href: 'file:///bergamot.js'}, addEventListener() {}},
  importScripts() {}, addEventListener() {}, console: new console.Console(process.stderr),
  performance, TextDecoder, TextEncoder, URL, setTimeout, clearTimeout,
});
async function main() {
  for (const name of ['bergamot.js', 'worker.js']) vm.runInContext(read(name).toString(), runtime);
  const utils = vm.runInContext('BergamotUtils', runtime);
  const engine = await utils.initializeWasm(bytes('bergamot-translator.wasm'));
  const files = {};
  for (const [type, name] of Object.entries({
    model: 'model.enru.intgemm.alphas.bin', vocab: 'vocab.enru.spm', lex: 'lex.50.50.enru.s2t.bin'
  })) files[type] = {record: {name}, buffer: bytes(name)};
  const model = utils.constructSingleTranslationModel(engine, {
    sourceLanguage: 'en', targetLanguage: 'ru', languageModelFiles: files,
  });
  const service = new engine.BlockingService({cacheSize: 0});
  const translated = JSON.parse(fs.readFileSync(0, 'utf8')).map(text => {
    const {messages, options} = utils.getTranslationArgs(engine, text, false);
    const result = service.translate(model, messages, options);
    const first = result.get(0);
    const ru = first.getTranslatedText();
    first.delete(); result.delete(); messages.delete(); options.delete();
    return ru;
  });
  process.stdout.write(JSON.stringify(translated));
}
main().catch(err => { console.error(err); process.exitCode = 1; });
