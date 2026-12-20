const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) {
    return 'Unavailable';
  }
  const abs = Math.max(0, bytes);
  if (abs < 1024) {
    return `${abs} B`;
  }
  let idx = 0;
  let value = abs;
  while (value >= 1024 && idx < UNITS.length - 1) {
    value /= 1024;
    idx += 1;
  }
  return `${value.toFixed(2)} ${UNITS[idx]}`;
}

export function formatTimestamp(iso: string | null | undefined, emptyLabel = 'None'): string {
  if (!iso) {
    return emptyLabel;
  }
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) {
    return iso;
  }
  return `${new Date(ms).toLocaleString()} (${iso})`;
}

export function isWithin24Hours(iso: string, referenceIso?: string): boolean {
  const targetMs = Date.parse(iso);
  if (!Number.isFinite(targetMs)) {
    return false;
  }
  const refMs = referenceIso ? Date.parse(referenceIso) : Date.now();
  const baseMs = Number.isFinite(refMs) ? refMs : Date.now();
  return baseMs - targetMs <= 86_400_000;
}

export function safeDownloadName(imageId: string, mimeType: string): string {
  const cleanId = imageId.replace(/[^a-z0-9-]/gi, '');
  const ext =
    mimeType === 'image/png' ? 'png' : mimeType === 'image/webp' ? 'webp' : 'jpg';
  return `${cleanId || 'original'}.${ext}`;
}

export function normalizeFolderFilter(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return '';
  }
  if (trimmed.includes('\\') || /[\u0000-\u001F\u007F]/.test(trimmed)) {
    return null;
  }
  const segments = trimmed.split('/').filter(Boolean);
  if (segments.length === 0) {
    return '';
  }
  for (const seg of segments) {
    if (seg === '.' || seg === '..') {
      return null;
    }
  }
  const joined = segments.join('/');
  return joined.length <= 512 ? joined : null;
}
