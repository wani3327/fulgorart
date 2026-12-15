-- Only a single-character illustration is suitable as a CCIP reference.
-- Removing its manual tag also withdraws it from the library.
CREATE TABLE character_reference (
    image_id INTEGER PRIMARY KEY,
    tag_id INTEGER NOT NULL,
    FOREIGN KEY (image_id, tag_id) REFERENCES image_tag(image_id, tag_id) ON DELETE CASCADE
);

-- Only outstanding suggestions live here. The desktop owns the vectors.
CREATE TABLE tag_suggestion (
    image_id INTEGER NOT NULL REFERENCES image_asset(id) ON DELETE CASCADE,
    tag_id INTEGER NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
    source TEXT NOT NULL,
    version TEXT NOT NULL,
    score REAL,
    PRIMARY KEY (image_id, source, tag_id)
) WITHOUT ROWID;

CREATE TABLE rejected_tag (
    image_id INTEGER NOT NULL REFERENCES image_asset(id) ON DELETE CASCADE,
    tag_id INTEGER NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
    PRIMARY KEY (image_id, tag_id)
) WITHOUT ROWID;

CREATE INDEX idx_tag_job_image ON tag_job(image_id);
