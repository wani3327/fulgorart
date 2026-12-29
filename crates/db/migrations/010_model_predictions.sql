CREATE TABLE model_prediction (
    image_id INTEGER NOT NULL REFERENCES image_asset(id) ON DELETE CASCADE,
    tag_id INTEGER NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK(source IN ('wd14', 'pixai')),
    score REAL,
    PRIMARY KEY(image_id, tag_id, source)
) WITHOUT ROWID;

INSERT INTO model_prediction(image_id, tag_id, source, score)
SELECT image_id, tag_id, source, score FROM image_tag WHERE source IN ('wd14', 'pixai');
