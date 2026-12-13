import { useCallback, useEffect, useRef, useState } from 'react';

export type WsMessageHandler = (msg: any) => void;
export type WsBinaryHandler = (blob: Blob) => void;

export function useWebSocketClient(
  onMessage: WsMessageHandler,
  onBinary?: WsBinaryHandler
) {
  const wsRef = useRef<WebSocket | null>(null);
  const handlerRef = useRef(onMessage);
  handlerRef.current = onMessage;
  const binaryHandlerRef = useRef(onBinary);
  binaryHandlerRef.current = onBinary;

  const [connected, setConnected] = useState(false);
  const [rttMs, setRttMs] = useState<number | null>(null);
  const lastRttRef = useRef<number | null>(null);
  const reconnectTimerRef = useRef<number | null>(null);
  const unmountedRef = useRef(false);

  const connect = useCallback(() => {
    if (unmountedRef.current) return;
    if (
      wsRef.current &&
      (wsRef.current.readyState === WebSocket.OPEN ||
        wsRef.current.readyState === WebSocket.CONNECTING)
    ) {
      return;
    }

    if (reconnectTimerRef.current) {
      clearTimeout(reconnectTimerRef.current);
      reconnectTimerRef.current = null;
    }

    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${proto}//${window.location.host}/ws`;
    const ws = new WebSocket(wsUrl);
    ws.binaryType = 'blob';
    wsRef.current = ws;

    ws.onopen = () => {
      setConnected(true);
      ws.send(JSON.stringify({ type: 'ping', t: Date.now() }));
    };

    ws.onmessage = (ev) => {
      if (ev.data instanceof Blob) {
        binaryHandlerRef.current?.(ev.data);
        return;
      }
      if (typeof ev.data !== 'string') return;
      try {
        const msg = JSON.parse(ev.data);
        if (msg.type === 'pong' && typeof msg.t === 'number') {
          const rtt = Math.max(1, Date.now() - msg.t);
          lastRttRef.current = rtt;
          setRttMs(rtt);
          return;
        }
        handlerRef.current(msg);
      } catch {
        // Ignore malformed frame
      }
    };

    ws.onclose = () => {
      setConnected(false);
      if (wsRef.current === ws) {
        wsRef.current = null;
      }
      if (!unmountedRef.current && !reconnectTimerRef.current) {
        reconnectTimerRef.current = window.setTimeout(() => {
          reconnectTimerRef.current = null;
          connect();
        }, 1200);
      }
    };

    ws.onerror = () => {
      // onclose handles reconnect
    };
  }, []);

  useEffect(() => {
    unmountedRef.current = false;
    connect();
    const pingTimer = window.setInterval(() => {
      if (wsRef.current?.readyState === WebSocket.OPEN) {
        wsRef.current.send(
          JSON.stringify({ type: 'ping', t: Date.now(), lastRtt: lastRttRef.current })
        );
      }
    }, 3500);

    return () => {
      unmountedRef.current = true;
      clearInterval(pingTimer);
      if (reconnectTimerRef.current) {
        clearTimeout(reconnectTimerRef.current);
        reconnectTimerRef.current = null;
      }
      try {
        wsRef.current?.close();
      } catch {}
      wsRef.current = null;
    };
  }, [connect]);

  const send = useCallback((payload: Record<string, unknown>) => {
    if (wsRef.current?.readyState === WebSocket.OPEN) {
      wsRef.current.send(JSON.stringify(payload));
      return true;
    }
    return false;
  }, []);

  const sendBinary = useCallback((data: Blob | ArrayBuffer) => {
    if (wsRef.current?.readyState === WebSocket.OPEN) {
      wsRef.current.send(data);
      return true;
    }
    return false;
  }, []);

  const getBufferedAmount = useCallback(() => {
    return wsRef.current?.bufferedAmount ?? 0;
  }, []);

  return { connected, rttMs, send, sendBinary, getBufferedAmount };
}
