-- NULL expiry means complete, including pre-migration assets. Keep the final
-- token to acknowledge a retried completion even after tagging has started.
ALTER TABLE image_asset ADD COLUMN upload_token TEXT;
ALTER TABLE image_asset ADD COLUMN upload_expires_at INTEGER;
UPDATE image_asset SET upload_expires_at = 0
 WHERE id IN (SELECT image_id FROM tag_job WHERE status = 'uploading');

ALTER TABLE tag_job ADD COLUMN claim_token TEXT;
ALTER TABLE tag_job ADD COLUMN claim_expires_at INTEGER;
UPDATE tag_job SET claim_expires_at = 0 WHERE status = 'running';

-- Keys are never reused. Filter out any shared legacy key still in use and
-- wait beyond outstanding signed PUTs before treating it as a cleanup candidate.
CREATE TABLE abandoned_upload (
    s3_key_base TEXT PRIMARY KEY NOT NULL,
    abandoned_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE VIEW cleanup_candidates AS
SELECT * FROM abandoned_upload AS u
 WHERE u.abandoned_at < unixepoch() - 86400 AND NOT EXISTS (
     SELECT 1 FROM image_asset WHERE s3_key_base = u.s3_key_base
 );

-- Duplicates can belong to another post, and several positions can share
-- one asset. Record source membership independently of gallery attribution.
CREATE TABLE post_media (
    post_id INTEGER NOT NULL REFERENCES post(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK(position >= 0 AND position < expected_count),
    expected_count INTEGER NOT NULL,
    image_id INTEGER NOT NULL REFERENCES image_asset(id),
    PRIMARY KEY (post_id, position)
);
