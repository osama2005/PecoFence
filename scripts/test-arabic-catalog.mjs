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
const merged = { ...en, ...ar };
const config = JSON.parse(configJson);
assert(config.$defs.Language.enum.includes('ar'));
assert(html.includes('<option value="ar" data-language-name>العربية (تجريبية)</option>'));
assert(Object.keys(ar).length >= 600 && Object.keys(merged).length === Object.keys(en).length);
assert(Object.values(ar).every(v => /\p{Script=Arabic}/u.test(v)), 'The preview overlay must not count untranslated English');

const element = { lang: 'zh-CN', dir: 'ltr' };
const node = (nodeValue, ignore = false) => ({ nodeValue, parentElement: { closest: () => ignore } });
const app = node('  常规  '), filename = node('ملف Report (2026).pdf'), keep = node('简体中文', true);
const context = {
  NodeFilter: { SHOW_TEXT: 4 },
  window: { PECOFENCE_LOCALE: { locale: 'ar', translations: merged } },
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
const fallback = Object.keys(en).find(key => !(key in ar));
assert.equal(i18n.text(fallback), en[fallback]);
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
assert(i18n.set('ar', merged));
assert.equal(element.dir, 'rtl');
console.log('Arabic locale entry, overlay, fallback, one-pass formatting, and live direction switching passed');
