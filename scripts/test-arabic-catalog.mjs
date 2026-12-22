// Offline smoke tests for the real settings i18n script, not a browser layout test.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

const read = name => readFile(new URL(name, import.meta.url), 'utf8');
const [enJson, arJson, js, html, configJson] = await Promise.all([
  read('../locales/en.json'), read('../locales/ar.json'), read('../ui/i18n.js'),
  read('../ui/settings.html'), read('../site/schema/config.json'),
]);
const en = JSON.parse(enJson), ar = JSON.parse(arJson);
const config = JSON.parse(configJson);
assert(config.$defs.Language.enum.includes('ar'));
assert(html.includes('<option value="ar" data-language-name>العربية</option>'));
assert.deepEqual(Object.keys(ar).sort(), Object.keys(en).sort());
const technical = new Map([["{0} 项","{0}"],["图标大小\u0004小","S"],["图标大小\u0004中","M"],["图标大小\u0004较大","L"],["图标大小\u0004大","XL"],["{0}：{1}","{0}: {1}"],["键名\u0004Ctrl","Ctrl"],["键名\u0004Shift","Shift"],["键名\u0004Enter","Enter"],["键名\u0004Esc","Esc"],["键名\u0004Backspace","Backspace"],["键名\u0004Insert","Insert"],["键名\u0004Delete","Delete"],["键名\u0004Home","Home"],["键名\u0004End","End"],["键名\u0004PageUp","Page Up"],["键名\u0004PageDown","Page Down"],["、","، "],["“{0}”","“{0}”"],["天气.ps1","weather.ps1"],["GitHub 动态.ps1","github.ps1"],["电脑状态.ps1","pc-status.ps1"],["50 个","50"],["100 个","100"],["200 个","200"],["500 个","500"],["1000 个","1000"],["{0} 个","{0}"]]);
for (const [key, value] of Object.entries(ar)) {
  if (technical.has(key)) assert.equal(value, technical.get(key), key);
  else assert(/\p{Script=Arabic}/u.test(value), key);
}

const element = { lang: 'zh-CN', dir: 'ltr' };
const node = (nodeValue, ignore = false) => ({ nodeValue, parentElement: { closest: () => ignore } });
const app = node('  常规  '), filename = node('ملف Report (2026).pdf'), keep = node('简体中文', true);
const context = {
  NodeFilter: { SHOW_TEXT: 4 },
  window: { PECOFENCE_LOCALE: { locale: 'ar', translations: ar } },
  document: {
    documentElement: element,
    createTreeWalker: root => { let i = 0; return { nextNode: () => root.textNodes[i++] }; },
  },
};
vm.runInNewContext(js, context, { filename: 'ui/i18n.js' });
const i18n = context.window.PecoFenceI18n;
assert.equal(element.lang, 'ar');
assert.equal(element.dir, 'rtl');
assert.equal(i18n.text('常规'), 'عام');
assert.equal(i18n.text('查找设置'), 'ابحث في الإعدادات');
assert.equal(i18n.text('不存在的消息'), '不存在的消息');
const mixed = 'ملف Report {1}.pdf';
assert(i18n.format('已删除栅栏“{0}”', mixed).includes(mixed), 'Formatting altered the mixed-language name');

const repaint = i18n.capture({ textNodes: [app, keep], querySelectorAll: () => [] });
// A filename is appended after capture, like native names supplied after page setup.
repaint();
assert.equal(app.nodeValue, '  عام  ');
assert.equal(keep.nodeValue, '简体中文');
assert.equal(filename.nodeValue, 'ملف Report (2026).pdf');
assert(i18n.set('en', en));
repaint();
assert.equal(element.dir, 'ltr');
assert.equal(app.nodeValue, '  General  ');
assert(i18n.set('zh-CN', {}));
repaint();
assert.equal(app.nodeValue, '  常规  ');
assert.equal(i18n.text('新建\x04文件夹'), '文件夹');
assert(i18n.set('ar', ar));
assert.equal(element.dir, 'rtl');
console.log('Arabic locale entry, exact catalog parity, fallback for unknown keys, one-pass formatting, and live direction switching passed');
