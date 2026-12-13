import { useEffect, useState } from 'react';
import { HostConsole } from './components/HostConsole';
import { MobileRemote } from './components/MobileRemote';

function detectInitialMode(): 'host' | 'remote' {
  const params = new URLSearchParams(window.location.search);
  const modeParam = params.get('mode');
  if (modeParam === 'host') return 'host';
  if (modeParam === 'remote') return 'remote';

  const host = window.location.hostname;
  if (host === 'localhost' || host === '127.0.0.1' || host === '::1') {
    return 'host';
  }
  return 'remote';
}

export function App() {
  const isLocalHostName =
    window.location.hostname === 'localhost' ||
    window.location.hostname === '127.0.0.1' ||
    window.location.hostname === '::1';

  const [mode, setMode] = useState<'host' | 'remote'>(detectInitialMode);
  const [theme, setTheme] = useState<'light' | 'dark'>(() => {
    try {
      const saved = localStorage.getItem('remote_laptop_theme');
      if (saved === 'dark' || saved === 'light') return saved;
    } catch {}
    return 'light';
  });

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', theme);
    try {
      localStorage.setItem('remote_laptop_theme', theme);
    } catch {}
  }, [theme]);

  const toggleTheme = () => setTheme((t) => (t === 'light' ? 'dark' : 'light'));

  if (mode === 'host') {
    return (
      <HostConsole
        theme={theme}
        onToggleTheme={toggleTheme}
        onSwitchPreviewRemote={
          isLocalHostName ? () => setMode('remote') : undefined
        }
      />
    );
  }

  return (
    <MobileRemote
      theme={theme}
      onToggleTheme={toggleTheme}
      onSwitchToHost={isLocalHostName ? () => setMode('host') : undefined}
    />
  );
}

export default App;
