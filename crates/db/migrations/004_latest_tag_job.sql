-- SQLite can scan equal image IDs in reverse rowid order for the latest job.
CREATE INDEX IF NOT EXISTS idx_tag_job_image_id ON tag_job(image_id);
