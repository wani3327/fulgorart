ALTER TABLE image_asset ADD COLUMN deleted_at TEXT;
CREATE INDEX idx_image_asset_deleted_at ON image_asset(deleted_at);
CREATE INDEX idx_image_asset_post ON image_asset(post_id);
CREATE INDEX idx_tag_category ON tag(category);
