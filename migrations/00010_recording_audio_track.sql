ALTER TABLE config_recording
ADD COLUMN surround_audio INTEGER NOT NULL DEFAULT 0 CHECK (surround_audio IN (0, 1));
