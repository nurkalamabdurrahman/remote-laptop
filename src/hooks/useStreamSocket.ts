import { useCallback, useEffect, useRef, useState } from 'react';

interface UseStreamSocketOptions {
  enabled: boolean;
  role: 'host' | 'remote';
  clientId?: string;
  streamKey?: string;
  rttMs?: number | null;
  onFrame?: (blob: Blob, sendAck: () => void) => void;
}

export function useStreamSocket({
  enabled,
  role,
  clientId,
  streamKey,
  rttMs,
  onFrame,
}: UseStreamSocketOptions) {
  const wsRef = useRef<WebSocket | null>(null);
  const onFrameRef = useRef(onFrame);
  onFrameRef.current = onFrame;
  const rttRef = useRef(rttMs);
  rttRef.current = rttMs;
  const reconnectTimerRef = useRef<number | null>(null);
  const [streamConnected, setStreamConnected] = useState(false);

  useEffect(() => {
    if (!enabled || (role === 'remote' && (!clientId || !streamKey))) {
      if (reconnectTimerRef.current) {
        clearTimeout(reconnectTimerRef.current);
        reconnectTimerRef.current = null;
      }
      try {
        wsRef.current?.close();
      } catch {}
      wsRef.current = null;
      setStreamConnected(false);
      return;
    }

    let disposed = false;

    const connect = () => {
      if (disposed) return;
      if (
        wsRef.current &&
        (wsRef.current.readyState === WebSocket.OPEN ||
          wsRef.current.readyState === WebSocket.CONNECTING)
      ) {
        return;
      }

      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const qs =
        role === 'host'
          ? 'role=host'
          : `role=remote&clientId=${encodeURIComponent(clientId || '')}&key=${encodeURIComponent(streamKey || '')}`;
      const ws = new WebSocket(`${proto}//${window.location.host}/ws-stream?${qs}`);
      ws.binaryType = 'blob';
      wsRef.current = ws;

      const sendAck = () => {
        if (ws.readyState === WebSocket.OPEN) {
          ws.send(
            JSON.stringify({
              type: 'ack',
              rtt: typeof rttRef.current === 'number' ? rttRef.current : undefined,
            })
          );
        }
      };

      ws.onopen = () => {
        if (!disposed) setStreamConnected(true);
      };

      ws.onmessage = (ev) => {
        if (ev.data instanceof Blob) {
          if (onFrameRef.current) {
            onFrameRef.current(ev.data, sendAck);
          } else {
            sendAck();
          }
        }
      };

      ws.onclose = () => {
        if (wsRef.current === ws) wsRef.current = null;
        if (!disposed) {
          setStreamConnected(false);
          if (!reconnectTimerRef.current) {
            reconnectTimerRef.current = window.setTimeout(() => {
              reconnectTimerRef.current = null;
              connect();
            }, 900);
          }
        }
      };

      ws.onerror = () => {
        // onclose handles reconnect
      };
    };

    connect();

    return () => {
      disposed = true;
      if (reconnectTimerRef.current) {
        clearTimeout(reconnectTimerRef.current);
        reconnectTimerRef.current = null;
      }
      try {
        wsRef.current?.close();
      } catch {}
      wsRef.current = null;
      setStreamConnected(false);
    };
  }, [clientId, enabled, role, streamKey]);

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

  return { streamConnected, sendBinary, getBufferedAmount };
}
