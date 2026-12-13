import os from 'node:os';

const BOOST_KEYWORDS = ['wi-fi', 'wifi', 'wlan', 'wireless', 'ethernet', 'lan'];
const PENALTY_KEYWORDS = [
  'virtualbox',
  'vmware',
  'vethernet',
  'hyper-v',
  'wsl',
  'docker',
  'tailscale',
  'zerotier',
  'loopback',
  'bluetooth',
  'radmin',
  'hamachi',
  'vbox',
];

function scoreInterface(name, address) {
  const lower = name.toLowerCase();
  let score = 50;

  for (const kw of BOOST_KEYWORDS) {
    if (lower.includes(kw)) score += 40;
  }
  for (const kw of PENALTY_KEYWORDS) {
    if (lower.includes(kw)) score -= 80;
  }

  if (address.startsWith('169.254.')) score -= 100;
  if (address.startsWith('192.168.100.')) score -= 50;
  if (address.startsWith('192.168.1.') || address.startsWith('192.168.0.')) score += 20;
  if (address.startsWith('10.') || address.startsWith('172.')) score += 10;

  return score;
}

export function getLanInterfaces() {
  const nets = os.networkInterfaces();
  const candidates = [];

  for (const [name, addrs] of Object.entries(nets)) {
    if (!addrs) continue;
    for (const info of addrs) {
      if (info.family !== 'IPv4' || info.internal) continue;
      candidates.push({
        name,
        address: info.address,
        score: scoreInterface(name, info.address),
      });
    }
  }

  candidates.sort((a, b) => b.score - a.score);
  const primaryIp = candidates.length > 0 ? candidates[0].address : '127.0.0.1';
  return { primaryIp, candidates };
}
