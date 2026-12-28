import type {
  ApiErrorEnvelope,
  CallLogDto,
  ContactDto,
  CreateInvitationResponse,
  DeleteContactsResponse,
  DeleteImagesResponse,
  DeviceDto,
  GalleryFilters,
  GalleryItemDto,
  HealthResponse,
  OverviewResponse,
  PageDto,
  SettingsDto,
  StorageDto,
} from './types';

export const ADMIN_CLIENT_HEADER = 'X-Private-Photos-Client';
export const ADMIN_CLIENT_VALUE = 'admin-v1';
export const MAX_FILE_BYTES_CAP = 67_108_864;

export type ApiErrorKind =
  | 'network_or_lna'
  | 'role_or_auth'
  | 'conflict'
  | 'integrity_hold'
  | 'rate_limited'
  | 'unavailable'
  | 'validation'
  | 'not_found'
  | 'redirect'
  | 'unknown';

export class ApiClientError extends Error {
  readonly status: number;
  readonly code: string;
  readonly requestId?: string;
  readonly retryAfterSeconds?: number;
  readonly kind: ApiErrorKind;

  constructor(params: {
    status: number;
    code: string;
    message: string;
    requestId?: string;
    retryAfterSeconds?: number;
    kind: ApiErrorKind;
  }) {
    super(params.message);
    this.name = 'ApiClientError';
    this.status = params.status;
    this.code = params.code;
    this.requestId = params.requestId;
    this.retryAfterSeconds = params.retryAfterSeconds;
    this.kind = params.kind;
  }
}

export function validateApiBaseUrl(raw?: string): string {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) {
    return '';
  }
  if (trimmed.includes('*') || /\s/.test(trimmed)) {
    throw new Error('VITE_API_BASE_URL must be an explicit HTTPS origin without wildcards');
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error('VITE_API_BASE_URL must be a valid HTTPS origin');
  }
  if (parsed.protocol !== 'https:') {
    throw new Error('VITE_API_BASE_URL must use https://');
  }
  if (parsed.username || parsed.password || parsed.search || parsed.hash) {
    throw new Error('VITE_API_BASE_URL must contain only scheme, host, and optional port');
  }
  if (parsed.pathname !== '/' || trimmed.endsWith('/')) {
    throw new Error('VITE_API_BASE_URL must not contain a path or trailing slash');
  }
  return parsed.origin;
}

export type PreviewFetchResult =
  | { kind: 'ready'; blob: Blob }
  | { kind: 'pending'; retryAfterSeconds: number };

type FetchLike = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

function sleepWithAbort(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) {
    return Promise.reject(new DOMException('Aborted', 'AbortError'));
  }
  return new Promise((resolve, reject) => {
    const timer = window.setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      window.clearTimeout(timer);
      reject(new DOMException('Aborted', 'AbortError'));
    };
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

function classifyErrorKind(status: number, code: string): ApiErrorKind {
  if (status === 401 || status === 403) return 'role_or_auth';
  if (status === 404) return 'not_found';
  if (status === 409) return code === 'integrity_hold' ? 'integrity_hold' : 'conflict';
  if (status === 422 || status === 400) return 'validation';
  if (status === 429) return 'rate_limited';
  if (status === 503) return 'unavailable';
  return 'unknown';
}

export class ApiClient {
  readonly baseUrl: string;
  private readonly fetchImpl: FetchLike;
  private readonly onRoleFailure?: () => void;
  private readonly roleFailureListeners = new Set<() => void>();

  constructor(options?: {
    baseUrl?: string;
    fetchImpl?: FetchLike;
    onRoleFailure?: () => void;
  }) {
    this.baseUrl = validateApiBaseUrl(options?.baseUrl ?? import.meta.env.VITE_API_BASE_URL);
    this.fetchImpl = options?.fetchImpl ?? ((input, init) => window.fetch(input, init));
    this.onRoleFailure = options?.onRoleFailure;
  }

  subscribeToRoleFailure(listener: () => void): () => void {
    this.roleFailureListeners.add(listener);
    return () => { this.roleFailureListeners.delete(listener); };
  }

  private buildUrl(apiPath: string): string {
    return `${this.baseUrl}/api/v1${apiPath}`;
  }

  private async executeRaw(
    apiPath: string,
    options: {
      method: 'GET' | 'POST' | 'PUT' | 'DELETE';
      body?: unknown;
      accept?: string;
      signal?: AbortSignal;
      maxReadRetries?: number;
    },
  ): Promise<Response> {
    const isRead = options.method === 'GET';
    const maxAttempts = isRead ? 1 + (options.maxReadRetries ?? 2) : 1;

    for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
      const headers: Record<string, string> = {
        [ADMIN_CLIENT_HEADER]: ADMIN_CLIENT_VALUE,
        Accept: options.accept ?? 'application/json',
      };
      let bodyStr: string | undefined;
      if (options.body !== undefined) {
        headers['Content-Type'] = 'application/json';
        bodyStr = JSON.stringify(options.body);
      }

      let resp: Response;
      try {
        resp = await this.fetchImpl(this.buildUrl(apiPath), {
          method: options.method,
          headers,
          body: bodyStr,
          credentials: 'omit',
          redirect: 'error',
          cache: 'no-store',
          signal: options.signal,
        });
      } catch (err: unknown) {
        if (err instanceof DOMException && err.name === 'AbortError') {
          throw err;
        }
        if (attempt + 1 < maxAttempts) {
          await sleepWithAbort(300 * (attempt + 1), options.signal);
          continue;
        }
        throw new ApiClientError({
          status: 0,
          code: 'network_or_lna',
          message:
            'Unable to reach private server. Check Tailscale tunnel, HTTPS certificate trust, CORS, or browser Local Network Access prompt.',
          kind: 'network_or_lna',
        });
      }

      if (resp.type === 'opaqueredirect' || (resp.status >= 300 && resp.status < 400)) {
        throw new ApiClientError({
          status: resp.status,
          code: 'redirect_refused',
          message: 'Unexpected HTTP redirect refused.',
          kind: 'redirect',
        });
      }

      if (resp.ok || resp.status === 202) {
        return resp;
      }

      const retryHeader = resp.headers.get('Retry-After');
      const retryAfterSeconds = retryHeader ? Number.parseInt(retryHeader, 10) : undefined;
      const validRetry =
        retryAfterSeconds !== undefined && Number.isFinite(retryAfterSeconds) && retryAfterSeconds > 0
          ? retryAfterSeconds
          : undefined;

      if (isRead && (resp.status === 429 || resp.status === 503) && attempt + 1 < maxAttempts) {
        const waitMs = Math.min(5_000, (validRetry ?? 1) * 1_000);
        await sleepWithAbort(waitMs, options.signal);
        continue;
      }

      let code = `http_${resp.status}`;
      let message = `Request failed (${resp.status})`;
      let requestId: string | undefined;
      try {
        const envelope = (await resp.json()) as ApiErrorEnvelope;
        if (envelope?.error?.code) code = envelope.error.code;
        if (envelope?.error?.message) message = envelope.error.message;
        if (envelope?.error?.request_id) requestId = envelope.error.request_id;
      } catch {
        // Non-JSON error body
      }

      if (options.signal?.aborted) {
        throw new DOMException('Aborted', 'AbortError');
      }
      if (resp.status === 401 || resp.status === 403) {
        this.onRoleFailure?.();
        this.roleFailureListeners.forEach(listener => listener());
      }

      throw new ApiClientError({
        status: resp.status,
        code,
        message,
        requestId,
        retryAfterSeconds: validRetry,
        kind: classifyErrorKind(resp.status, code),
      });
    }

    throw new ApiClientError({
      status: 0,
      code: 'exhausted',
      message: 'Exhausted read attempts',
      kind: 'unknown',
    });
  }

  async fetchHealth(signal?: AbortSignal): Promise<HealthResponse> {
    const resp = await this.executeRaw('/health', { method: 'GET', signal, maxReadRetries: 0 });
    return (await resp.json()) as HealthResponse;
  }

  async fetchOverview(signal?: AbortSignal): Promise<OverviewResponse> {
    const resp = await this.executeRaw('/admin/overview', { method: 'GET', signal });
    return (await resp.json()) as OverviewResponse;
  }

  async fetchDevices(cursor?: string | null, limit = 40, signal?: AbortSignal): Promise<PageDto<DeviceDto>> {
    const qs = new URLSearchParams();
    qs.set('limit', String(limit));
    if (cursor) qs.set('cursor', cursor);
    const resp = await this.executeRaw(`/admin/devices?${qs.toString()}`, { method: 'GET', signal });
    return (await resp.json()) as PageDto<DeviceDto>;
  }

  async createInvitation(peerId: string): Promise<CreateInvitationResponse> {
    const resp = await this.executeRaw('/admin/invitations', {
      method: 'POST',
      body: { peer_id: peerId.trim() },
    });
    return (await resp.json()) as CreateInvitationResponse;
  }

  async revokeDevice(deviceId: string): Promise<DeviceDto> {
    const resp = await this.executeRaw(`/admin/devices/${encodeURIComponent(deviceId)}/revocation`, {
      method: 'PUT',
      body: {},
    });
    return (await resp.json()) as DeviceDto;
  }

  async reopenDevice(deviceId: string): Promise<DeviceDto> {
    const resp = await this.executeRaw(`/admin/devices/${encodeURIComponent(deviceId)}/reopen`, {
      method: 'PUT',
      body: {},
    });
    return (await resp.json()) as DeviceDto;
  }

  async sendDeviceCommand(
    deviceId: string,
    command: 'ping' | 'scan_now' | 'upload_now' | 'sync_contacts',
  ): Promise<DeviceDto> {
    const resp = await this.executeRaw(`/admin/devices/${encodeURIComponent(deviceId)}/command`, {
      method: 'POST',
      body: { command },
    });
    return (await resp.json()) as DeviceDto;
  }

  async removeDevice(deviceId: string): Promise<void> {
    await this.executeRaw(`/admin/devices/${encodeURIComponent(deviceId)}`, {
      method: 'DELETE',
    });
  }

  async fetchGallery(
    filters: GalleryFilters,
    cursor?: string | null,
    limit = 40,
    signal?: AbortSignal,
  ): Promise<PageDto<GalleryItemDto>> {
    const qs = new URLSearchParams();
    qs.set('limit', String(limit));
    if (filters.deviceId) qs.set('device_id', filters.deviceId);
    if (filters.fromUtc) qs.set('from', filters.fromUtc);
    if (filters.toUtc) qs.set('to', filters.toUtc);
    if (filters.folder) qs.set('folder', filters.folder);
    if (filters.q) qs.set('q', filters.q);
    if (cursor) qs.set('cursor', cursor);
    const resp = await this.executeRaw(`/admin/gallery?${qs.toString()}`, { method: 'GET', signal });
    return (await resp.json()) as PageDto<GalleryItemDto>;
  }

  async deleteImage(imageId: string): Promise<DeleteImagesResponse> {
    const resp = await this.executeRaw(`/admin/images/${encodeURIComponent(imageId)}`, {
      method: 'DELETE',
    });
    return (await resp.json()) as DeleteImagesResponse;
  }

  async deleteImagesBatch(imageIds: string[]): Promise<DeleteImagesResponse> {
    const resp = await this.executeRaw('/admin/images/batch-delete', {
      method: 'POST',
      body: { image_ids: imageIds },
    });
    return (await resp.json()) as DeleteImagesResponse;
  }

  async deleteContact(contactId: string): Promise<DeleteContactsResponse> {
    const resp = await this.executeRaw(`/admin/contacts/${encodeURIComponent(contactId)}`, {
      method: 'DELETE',
    });
    return (await resp.json()) as DeleteContactsResponse;
  }

  async deleteContactsBatch(contactIds: string[]): Promise<DeleteContactsResponse> {
    const resp = await this.executeRaw('/admin/contacts/batch-delete', {
      method: 'POST',
      body: { contact_ids: contactIds },
    });
    return (await resp.json()) as DeleteContactsResponse;
  }

  async fetchContacts(
    params: { deviceId?: string; q?: string; cursor?: string | null; limit?: number },
    signal?: AbortSignal,
  ): Promise<PageDto<ContactDto>> {
    const qs = new URLSearchParams();
    qs.set('limit', String(params.limit ?? 200));
    if (params.deviceId) qs.set('device_id', params.deviceId);
    if (params.q) qs.set('q', params.q);
    if (params.cursor) qs.set('cursor', params.cursor);
    const resp = await this.executeRaw(`/admin/contacts?${qs.toString()}`, { method: 'GET', signal });
    return (await resp.json()) as PageDto<ContactDto>;
  }

  async fetchCallLogs(
    params: {
      deviceId?: string;
      callType?: string;
      q?: string;
      cursor?: string | null;
      limit?: number;
    },
    signal?: AbortSignal,
  ): Promise<PageDto<CallLogDto>> {
    const qs = new URLSearchParams();
    qs.set('limit', String(params.limit ?? 200));
    if (params.deviceId) qs.set('device_id', params.deviceId);
    if (params.callType) qs.set('call_type', params.callType);
    if (params.q) qs.set('q', params.q);
    if (params.cursor) qs.set('cursor', params.cursor);
    const resp = await this.executeRaw(`/admin/call-logs?${qs.toString()}`, { method: 'GET', signal });
    return (await resp.json()) as PageDto<CallLogDto>;
  }

  async fetchImagePreview(imageId: string, signal?: AbortSignal): Promise<PreviewFetchResult> {
    const resp = await this.executeRaw(`/admin/images/${encodeURIComponent(imageId)}/preview`, {
      method: 'GET',
      accept: 'image/jpeg,application/json',
      signal,
      maxReadRetries: 1,
    });
    if (resp.status === 202) {
      const retryHeader = resp.headers.get('Retry-After');
      const retrySecs = retryHeader ? Number.parseInt(retryHeader, 10) : 2;
      return {
        kind: 'pending',
        retryAfterSeconds: Number.isFinite(retrySecs) && retrySecs > 0 ? retrySecs : 2,
      };
    }
    const blob = await resp.blob();
    return { kind: 'ready', blob };
  }

  async fetchOriginalResponse(imageId: string, signal?: AbortSignal): Promise<Response> {
    const resp = await this.executeRaw(`/admin/images/${encodeURIComponent(imageId)}/original`, {
      method: 'GET',
      accept: 'image/jpeg,image/png,image/webp,*/*',
      signal,
      maxReadRetries: 0,
    });
    const cl = resp.headers.get('Content-Length');
    if (cl !== null) {
      const parsedLen = Number.parseInt(cl, 10);
      if (Number.isFinite(parsedLen) && parsedLen > MAX_FILE_BYTES_CAP) {
        throw new ApiClientError({
          status: 413,
          code: 'too_large',
          message: 'Original exceeds browser download byte cap',
          kind: 'validation',
        });
      }
    }
    return resp;
  }

  async fetchGalleryZipResponse(
    params: {
      deviceId?: string;
      from?: string;
      to?: string;
      folder?: string;
      q?: string;
    },
    signal?: AbortSignal,
  ): Promise<Response> {
    const sp = new URLSearchParams();
    if (params.deviceId) sp.set('device_id', params.deviceId);
    if (params.from) sp.set('from', params.from);
    if (params.to) sp.set('to', params.to);
    if (params.folder) sp.set('folder', params.folder);
    if (params.q) sp.set('q', params.q);
    const qs = sp.toString();
    const path = qs ? `/admin/gallery/zip?${qs}` : '/admin/gallery/zip';
    return this.executeRaw(path, {
      method: 'GET',
      accept: 'application/zip, */*',
      signal,
      maxReadRetries: 0,
    });
  }

  async fetchStorage(signal?: AbortSignal): Promise<StorageDto> {
    const resp = await this.executeRaw('/admin/storage', { method: 'GET', signal });
    return (await resp.json()) as StorageDto;
  }

  async fetchSettings(signal?: AbortSignal): Promise<SettingsDto> {
    const resp = await this.executeRaw('/admin/settings', { method: 'GET', signal });
    return (await resp.json()) as SettingsDto;
  }

  async updateSettings(settings: SettingsDto): Promise<SettingsDto> {
    const resp = await this.executeRaw('/admin/settings', {
      method: 'PUT',
      body: settings,
    });
    return (await resp.json()) as SettingsDto;
  }
}
