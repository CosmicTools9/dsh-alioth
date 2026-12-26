#!/usr/bin/env node
/**
 * mime-static.js — 静态服务 mime 表唯一实现(2026-11-11 双线收敛)
 *
 * 此前 scripts/gateway/frontend-server.js 与 scripts/meta/frontend-server.js 各持一份
 * 逐字节相同的 mimeTypes 表;两服务器的领域面(SPA/代理/WS vs 原型/物料)本就不同,
 * 真实共享面 = 本表——抽出后新增扩展名只改一处。
 * CommonJS(node 直跑,无构建步)。
 */
const fs = require('fs');
const path = require('path');

const mimeTypes = {
  '.html': 'text/html',
  '.js': 'application/javascript',
  '.css': 'text/css',
  '.json': 'application/json',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.gif': 'image/gif',
  '.svg': 'image/svg+xml',
  '.ico': 'image/x-icon',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.ttf': 'font/ttf',
  '.eot': 'application/vnd.ms-fontobject',
};

/** 扩展名 → Content-Type(小写点形态;未知扩展名 → null,调用方自定回退) */
function contentTypeFor(filePath) {
  const ext = path.extname(filePath).toLowerCase();
  return Object.prototype.hasOwnProperty.call(mimeTypes, ext) ? mimeTypes[ext] : null;
}

/** 同目录 .env 轻量装载(不覆盖已设环境变量;引号剥离)——两服务器同款形态单源 */
function loadDotEnv(dir) {
  const envPath = path.join(dir, '.env');
  if (!fs.existsSync(envPath)) return;
  const envContent = fs.readFileSync(envPath, 'utf-8');
  for (const line of envContent.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    const eqIdx = trimmed.indexOf('=');
    if (eqIdx === -1) continue;
    const key = trimmed.slice(0, eqIdx).trim();
    let val = trimmed.slice(eqIdx + 1).trim();
    if ((val.startsWith('"') && val.endsWith('"')) || (val.startsWith("'") && val.endsWith("'"))) {
      val = val.slice(1, -1);
    }
    if (!process.env[key]) {
      process.env[key] = val;
    }
  }
}

module.exports = { mimeTypes, contentTypeFor, loadDotEnv };
