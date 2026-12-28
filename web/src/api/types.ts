export type HealthResponse = {
  state: 'ready' | 'degraded';
  time: string;
};

export type OverviewResponse = {
  device_count: number;
  recent_device_count: number;
  verified_image_count: number;
  original_bytes: number;
  effective_headroom_bytes: number;
  last_success_at: string | null;
  health: 'ready' | 'degraded';
  as_of: string;
};

export type DeviceDto = {
  id: string;
  display_name: string;
  android_version: string;
  app_version: string;
  enrolled_at: string;
  last_seen_at: string;
  last_success_at: string | null;
  auth_status: 'active' | 'revoked' | string;
  revoked_at: string | null;
  completed_count: number;
  reported_state: string | null;
  reported_pending: number | null;
  reported_blocked: number | null;
  reported_error: string | null;
  reported_at: string | null;
  battery_pct?: number | null;
  is_charging?: boolean | null;
  battery_opt_ignored?: boolean | null;
  network_type?: string | null;
  last_error_detail?: string | null;
  pending_command?: string | null;
  pending_command_at?: string | null;
  last_command_ack?: string | null;
  last_command_ack_at?: string | null;
};

export type CreateInvitationResponse = {
  invite: string;
  expires_at: string;
  peer_id: string;
};

export type GalleryItemDto = {
  receipt_id: string;
  image_id: string;
  device_id: string;
  filename: string;
  folder: string | null;
  captured_at: string | null;
  backed_up_at: string;
  mime_type: string;
  width: number;
  height: number;
  size_bytes: number;
};

export type PageDto<T> = {
  items: T[];
  next_cursor: string | null;
  total_count?: number | null;
};

export type DeleteImagesResponse = {
  deleted_count: number;
  deleted_ids: string[];
};

export type DeleteContactsResponse = {
  deleted_count: number;
  deleted_ids: string[];
};

export type StorageDto = {
  total_bytes: number;
  available_bytes: number;
  original_bytes: number;
  preview_bytes: number;
  temp_bytes: number;
  quota_bytes: number;
  reserve_bytes: number;
  max_file_bytes: number;
  effective_headroom_bytes: number;
  owner_accepting: boolean;
  accepting: boolean;
  reason: 'ok' | 'owner_paused' | 'quota' | 'disk_low' | 'recovering' | 'integrity_hold' | string;
  measured_at: string;
};

export type SettingsDto = {
  quota_bytes: number;
  reserve_bytes: number;
  max_file_bytes: number;
  accepting: boolean;
  version: number;
};

export type ApiErrorEnvelope = {
  error?: {
    code?: string;
    message?: string;
    request_id?: string;
  };
};

export type GalleryFilters = {
  deviceId: string;
  fromUtc: string;
  toUtc: string;
  folder: string;
  q: string;
};

export type ContactDto = {
  id: string;
  device_id: string;
  device_name: string;
  contact_key: string;
  display_name: string;
  phone_numbers: string[];
  emails: string[];
  updated_at: string;
};

export type CallLogDto = {
  id: string;
  device_id: string;
  device_name: string;
  call_key: string;
  phone_number: string;
  contact_name: string | null;
  call_type: 'incoming' | 'outgoing' | 'missed' | 'other' | string;
  called_at: string;
  duration_sec: number;
};
