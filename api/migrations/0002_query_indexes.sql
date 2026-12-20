-- Query and constraint indexes matching DATABASE_DESIGN.md

CREATE UNIQUE INDEX idx_devices_active_peer_id
    ON devices(peer_id)
    WHERE auth_status = 'active';

CREATE UNIQUE INDEX idx_devices_token_digest
    ON devices(token_digest)
    WHERE token_digest IS NOT NULL;

CREATE INDEX idx_devices_enrolled_desc
    ON devices(enrolled_ms DESC, id DESC);

CREATE INDEX idx_devices_last_seen
    ON devices(last_seen_ms);

CREATE INDEX idx_device_images_backed_up
    ON device_images(backed_up_ms DESC, id DESC);

CREATE INDEX idx_device_images_device_backed_up
    ON device_images(device_id, backed_up_ms DESC, id DESC);

CREATE INDEX idx_device_images_image_id
    ON device_images(image_id);

CREATE INDEX idx_device_images_folder_backed_up
    ON device_images(folder, backed_up_ms DESC, id DESC);
