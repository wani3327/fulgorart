-- A NULL asset means the user permanently deleted this source position.
-- Keep every link, including copies attributed to another post.
ALTER TABLE post_media RENAME TO post_media_previous;

CREATE TABLE post_media (
    post_id INTEGER NOT NULL REFERENCES post(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK(position >= 0 AND position < expected_count),
    expected_count INTEGER,
    image_id INTEGER REFERENCES image_asset(id) ON DELETE SET NULL,
    PRIMARY KEY (post_id, position)
);
INSERT INTO post_media (post_id, position, expected_count, image_id)
SELECT post_id, position, expected_count, image_id FROM post_media_previous;
DROP TABLE post_media_previous;

CREATE INDEX idx_post_media_asset_position ON post_media(post_id, image_id, position);
CREATE INDEX idx_post_media_image ON post_media(image_id);

-- Older imports have no positions. Retain the evidence of a completed
-- import that would otherwise disappear along with its last asset.
CREATE TABLE purged_legacy_post (
    post_id INTEGER PRIMARY KEY REFERENCES post(id) ON DELETE CASCADE
);

-- Commit the cleanup work with the purge, then perform R2 calls outside
-- the SQLite write transaction. Object keys are never reused.
CREATE TABLE pending_trash_delete (
    s3_key_base TEXT PRIMARY KEY NOT NULL
);
