ALTER TABLE config_processing
ADD COLUMN stream_copy BOOLEAN NOT NULL DEFAULT FALSE CHECK (stream_copy IN (0, 1));

ALTER TABLE config_processing
ADD COLUMN stream_copy_audio_track INTEGER NOT NULL DEFAULT 1 CHECK (stream_copy_audio_track BETWEEN 1 AND 64);
