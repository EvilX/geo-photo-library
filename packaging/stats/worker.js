// Проверка обновлений GeoPhotoLibrary и анонимная статистика использования.
//
// GET /v1/latest — последний выпуск: {"tag_name": "v1.4.1"} (как у API GitHub).
//   Раз в неделю приложение добавляет параметры v, os, arch, pkg, age — такой запрос
//   увеличивает счётчик недели. Адрес клиента и заголовки не сохраняются, идентификатора
//   установки нет: число активных установок за неделю — это число таких запросов.
// GET /v1/stats — счётчики за последний год (открыто: личных данных в них нет).
// GET / — публичная страница со статистикой (stats.html, строит графики из /v1/stats).

import page from './stats.html';

const REPO = 'EvilX/geo-photo-library';
// Сколько секунд ответ GitHub считается свежим и через сколько повторять после сбоя.
const TTL = 15 * 60;
const RETRY = 60;

const OS = ['linux', 'macos', 'windows'];
const ARCH = ['x86_64', 'aarch64'];
const PKG = ['rpm', 'deb', 'flatpak', 'dmg', 'win', 'source'];
const VERSION = /^\d{1,4}(\.\d{1,4}){1,2}$/;

function json(body, status = 200, maxAge = 0) {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': maxAge ? `public, max-age=${maxAge}` : 'no-store',
      'access-control-allow-origin': '*',
    },
  });
}

// Понедельник текущей недели по UTC.
function weekStart(now) {
  const d = new Date(now);
  d.setUTCHours(0, 0, 0, 0);
  d.setUTCDate(d.getUTCDate() - ((d.getUTCDay() + 6) % 7));
  return d.toISOString().slice(0, 10);
}

// Параметры учитываемого запроса; null — их нет или они не из допустимых значений.
function ping(q) {
  const p = { version: q.get('v'), os: q.get('os'), arch: q.get('arch'), pkg: q.get('pkg'), age: Number(q.get('age')) };
  const ok = p.version && VERSION.test(p.version) && OS.includes(p.os) && ARCH.includes(p.arch)
    && PKG.includes(p.pkg) && [1, 2, 3, 4].includes(p.age);
  return ok ? p : null;
}

async function count(env, p) {
  await env.DB.prepare(
    `INSERT INTO pings (week, version, os, arch, pkg, age, n) VALUES (?, ?, ?, ?, ?, ?, 1)
     ON CONFLICT (week, version, os, arch, pkg, age) DO UPDATE SET n = n + 1`,
  ).bind(weekStart(Date.now()), p.version, p.os, p.arch, p.pkg, p.age).run();
}

// Спросить GitHub и запомнить ответ; при сбое прежний выпуск остаётся, повтор — через RETRY.
async function refresh(env) {
  const now = Math.floor(Date.now() / 1000);
  const headers = { 'user-agent': 'geo-photo-library-stats', accept: 'application/vnd.github+json' };
  if (env.GITHUB_TOKEN) headers.authorization = `Bearer ${env.GITHUB_TOKEN}`;
  let tag = null;
  try {
    const r = await fetch(`https://api.github.com/repos/${REPO}/releases/latest`, { headers });
    if (r.ok) tag = (await r.json()).tag_name;
    else console.log(`GitHub: HTTP ${r.status}`);
  } catch (e) {
    console.log(`GitHub: ${e}`);
  }
  if (typeof tag === 'string' && tag) {
    await env.DB.prepare(
      `INSERT INTO latest (id, tag, fetched) VALUES (1, ?, ?)
       ON CONFLICT (id) DO UPDATE SET tag = excluded.tag, fetched = excluded.fetched`,
    ).bind(tag, now).run();
    return tag;
  }
  await env.DB.prepare('UPDATE latest SET fetched = ? WHERE id = 1').bind(now - TTL + RETRY).run();
  return null;
}

async function latest(env, ctx) {
  const row = await env.DB.prepare('SELECT tag, fetched FROM latest WHERE id = 1').first();
  if (!row) return refresh(env);
  if (Date.now() / 1000 - row.fetched > TTL) ctx.waitUntil(refresh(env));
  return row.tag;
}

async function stats(env) {
  const since = weekStart(Date.now() - 52 * 7 * 86400 * 1000);
  const { results } = await env.DB.prepare(
    `SELECT week, os, arch, pkg, version, age, n FROM pings WHERE week >= ?
     ORDER BY week DESC, n DESC`,
  ).bind(since).all();
  const weeks = {};
  for (const r of results) weeks[r.week] = (weeks[r.week] || 0) + r.n;
  return { weeks, rows: results };
}

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    if (request.method !== 'GET') return json({ error: 'method not allowed' }, 405);
    if (url.pathname === '/v1/latest') {
      const p = ping(url.searchParams);
      // Счётчик не должен задерживать или ломать ответ о версии.
      if (p) ctx.waitUntil(count(env, p).catch((e) => console.log(`счётчик: ${e}`)));
      const tag = await latest(env, ctx);
      return tag ? json({ tag_name: tag }) : json({ error: 'latest release unknown' }, 502);
    }
    if (url.pathname === '/v1/stats') return json(await stats(env), 200, 300);
    if (url.pathname === '/' || url.pathname === '/stats') {
      return new Response(page, {
        headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'public, max-age=300' },
      });
    }
    return json({ error: 'not found' }, 404);
  },
};
