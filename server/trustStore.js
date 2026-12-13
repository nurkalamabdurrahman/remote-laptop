import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const STORE_PATH = path.join(__dirname, '.trusted-devices.json');

function loadDevices() {
  try {
    if (!fs.existsSync(STORE_PATH)) return [];
    const raw = fs.readFileSync(STORE_PATH, 'utf8');
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

function saveDevices(devices) {
  try {
    const tmp = STORE_PATH + '.tmp';
    fs.writeFileSync(tmp, JSON.stringify(devices, null, 2), 'utf8');
    fs.renameSync(tmp, STORE_PATH);
  } catch {
    // Ignore transient write errors
  }
}

let devices = loadDevices();

export function createTrustedDevice(deviceName, ip) {
  const now = new Date().toISOString();
  const record = {
    id: crypto.randomUUID(),
    token: crypto.randomBytes(32).toString('hex'),
    deviceName: String(deviceName || 'PHONE').slice(0, 32),
    ip: String(ip || ''),
    createdAt: now,
    lastSeen: now,
  };
  devices.unshift(record);
  if (devices.length > 30) devices.length = 30;
  saveDevices(devices);
  return record;
}

export function findByToken(token) {
  if (!token || typeof token !== 'string') return null;
  return devices.find((d) => d.token === token) || null;
}

export function touchToken(token, ip) {
  const rec = findByToken(token);
  if (!rec) return null;
  rec.lastSeen = new Date().toISOString();
  if (ip) rec.ip = String(ip);
  saveDevices(devices);
  return rec;
}

export function revokeById(id) {
  const idx = devices.findIndex((d) => d.id === id);
  if (idx === -1) return null;
  const [removed] = devices.splice(idx, 1);
  saveDevices(devices);
  return removed;
}

export function revokeByToken(token) {
  if (!token) return null;
  const idx = devices.findIndex((d) => d.token === token);
  if (idx === -1) return null;
  const [removed] = devices.splice(idx, 1);
  saveDevices(devices);
  return removed;
}

export function revokeAll() {
  devices = [];
  saveDevices(devices);
}

export function listTrustedDevices() {
  return devices.map((d) => ({
    id: d.id,
    deviceName: d.deviceName,
    ip: d.ip,
    createdAt: d.createdAt,
    lastSeen: d.lastSeen,
  }));
}
