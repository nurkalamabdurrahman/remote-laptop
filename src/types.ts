export type PermissionKey = 'screen' | 'input';

export type PermissionsMap = Record<PermissionKey, boolean>;

export type StreamQuality = 'fast' | 'bal' | 'hd';

export interface AuditEntry {
  id: string;
  ts: string;
  source: string;
  action: string;
  detail: string;
  allowed: boolean;
}

export interface RemoteClientInfo {
  id: string;
  deviceName: string;
  ip: string;
  connectedAt: string;
}

export interface TrustedDeviceInfo {
  id: string;
  deviceName: string;
  ip: string;
  createdAt: string;
  lastSeen: string;
}

export interface PendingApproval {
  id: string;
  deviceName: string;
  ip: string;
  requestedAt: string;
}

export interface HostState {
  pin: string;
  sessionId: string;
  approvalMode: 'auto_pin' | 'manual';
  isAdmin: boolean;
  permissions: PermissionsMap;
  hostStreaming: boolean;
  remotes: RemoteClientInfo[];
  trustedDevices: TrustedDeviceInfo[];
  pendingApprovals: PendingApproval[];
  auditLog: AuditEntry[];
}

export interface LanInterface {
  name: string;
  address: string;
  score: number;
}

export interface TunnelState {
  status: 'off' | 'starting' | 'online' | 'error';
  publicUrl: string | null;
  error: string | null;
  installed: boolean;
}

export interface ServerInfoResponse {
  ok: boolean;
  port: number;
  primaryIp: string;
  interfaces: LanInterface[];
  isLocalhost: boolean;
  approvalMode: 'auto_pin' | 'manual';
  permissions: PermissionsMap;
  pin?: string;
  connectUrl?: string;
  qrDataUrl?: string;
  tunnel?: TunnelState;
  publicConnectUrl?: string | null;
  publicQrDataUrl?: string | null;
}
