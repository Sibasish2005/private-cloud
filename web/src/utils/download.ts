import { ApiClient, ApiClientError, MAX_FILE_BYTES_CAP } from '../api/client';
import { safeDownloadName } from './format';

type SavePickerWindow = Window & {
  showSaveFilePicker?: (options?: {
    suggestedName?: string;
    types?: Array<{ description: string; accept: Record<string, string[]> }>;
  }) => Promise<{
    createWritable: () => Promise<WritableStream<Uint8Array>>;
  }>;
};

let activeDownloadCount = 0;

export async function downloadOriginalFromApi(
  apiClient: ApiClient,
  imageId: string,
  mimeType: string,
  signal: AbortSignal,
): Promise<void> {
  if (activeDownloadCount >= 1) {
    throw new Error('Another original download is already in progress');
  }
  activeDownloadCount += 1;
  let objectUrl: string | null = null;

  try {
    const resp = await apiClient.fetchOriginalResponse(imageId, signal);
    const suggestedName = safeDownloadName(imageId, mimeType);
    const pickerWindow = window as SavePickerWindow;

    if (typeof pickerWindow.showSaveFilePicker === 'function' && resp.body) {
      try {
        const handle = await pickerWindow.showSaveFilePicker({
          suggestedName,
          types: [{ description: 'Original image', accept: { [mimeType]: [`.${suggestedName.split('.').pop()}`] } }],
        });
        const writable = await handle.createWritable();
        await resp.body.pipeTo(writable, { signal });
        return;
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') {
          return;
        }
        // If user picker API fails unexpectedly before consumption isn't started, rethrow cleanly
        throw err;
      }
    }

    let blob: Blob;
    if (resp.body && typeof resp.body.getReader === 'function') {
      const reader = resp.body.getReader();
      const chunks: BlobPart[] = [];
      let total = 0;
      while (true) {
        if (signal.aborted) {
          await reader.cancel();
          throw new DOMException('Aborted', 'AbortError');
        }
        const { done, value } = await reader.read();
        if (done) break;
        if (value) {
          total += value.byteLength;
          if (total > MAX_FILE_BYTES_CAP) {
            await reader.cancel();
            throw new ApiClientError({
              status: 413,
              code: 'too_large',
              message: 'Downloaded original exceeds browser byte cap',
              kind: 'validation',
            });
          }
          chunks.push(new Uint8Array(value));
        }
      }
      blob = new Blob(chunks, { type: mimeType });
    } else {
      blob = await resp.blob();
      if (blob.size > MAX_FILE_BYTES_CAP) {
        throw new ApiClientError({
          status: 413,
          code: 'too_large',
          message: 'Downloaded original exceeds browser byte cap',
          kind: 'validation',
        });
      }
    }

    objectUrl = URL.createObjectURL(blob);
    const anchor = document.createElement('a');
    anchor.href = objectUrl;
    anchor.download = suggestedName;
    anchor.rel = 'noopener noreferrer';
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
  } finally {
    if (objectUrl) {
      URL.revokeObjectURL(objectUrl);
    }
    activeDownloadCount = Math.max(0, activeDownloadCount - 1);
  }
}

export async function downloadGalleryZipFromApi(
  apiClient: ApiClient,
  params: {
    deviceId?: string;
    from?: string;
    to?: string;
    folder?: string;
    q?: string;
  },
  signal: AbortSignal,
): Promise<void> {
  if (activeDownloadCount >= 1) {
    throw new Error('Another download is already in progress');
  }
  activeDownloadCount += 1;
  let objectUrl: string | null = null;

  try {
    const suggestedName = 'private-photos-backup.zip';
    const pickerWindow = window as SavePickerWindow;

    if (typeof pickerWindow.showSaveFilePicker === 'function') {
      let handle: { createWritable: () => Promise<WritableStream<Uint8Array>> };
      try {
        handle = await pickerWindow.showSaveFilePicker({
          suggestedName,
          types: [{ description: 'ZIP archive', accept: { 'application/zip': ['.zip'] } }],
        });
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') {
          return;
        }
        throw err;
      }
      const resp = await apiClient.fetchGalleryZipResponse(params, signal);
      if (!resp.body) {
        throw new Error('Server did not return a ZIP stream');
      }
      const writable = await handle.createWritable();
      try {
        await resp.body.pipeTo(writable, { signal });
      } catch (err) {
        await writable.abort().catch(() => undefined);
        throw err;
      }
      return;
    }

    const resp = await apiClient.fetchGalleryZipResponse(params, signal);
    const blob = await resp.blob();
    objectUrl = URL.createObjectURL(blob);
    const anchor = document.createElement('a');
    anchor.href = objectUrl;
    anchor.download = suggestedName;
    anchor.style.display = 'none';
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
  } finally {
    if (objectUrl) {
      URL.revokeObjectURL(objectUrl);
    }
    activeDownloadCount = Math.max(0, activeDownloadCount - 1);
  }
}
