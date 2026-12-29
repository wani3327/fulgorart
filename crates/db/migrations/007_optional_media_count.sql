-- Some extractors report positions without the total number of files.
ALTER TABLE post_media RENAME TO post_media_previous;

CREATE TABLE post_media (
    post_id INTEGER NOT NULL REFERENCES post(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK(position >= 0 AND position < expected_count),
    expected_count INTEGER,
    image_id INTEGER NOT NULL REFERENCES image_asset(id),
    PRIMARY KEY (post_id, position)
);

INSERT INTO post_media (post_id, position, expected_count, image_id)
SELECT post_id, position, expected_count, image_id FROM post_media_previous;

DROP TABLE post_media_previous;

CREATE INDEX idx_post_media_asset_position ON post_media(post_id, image_id, position);
