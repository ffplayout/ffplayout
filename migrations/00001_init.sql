-- Initial ffplayout schema for Turso. Applied atomically by the application.
CREATE TABLE "config_global" (
    id INTEGER PRIMARY KEY,
    secret TEXT NOT NULL UNIQUE,
    logs TEXT NOT NULL DEFAULT '/var/log/ffplayout',
    playlists TEXT NOT NULL DEFAULT '/var/lib/ffplayout/playlists',
    public TEXT NOT NULL DEFAULT '/usr/share/ffplayout/public',
    storage TEXT NOT NULL DEFAULT '/var/lib/ffplayout/tv-media',
    shared INTEGER NOT NULL DEFAULT 0,
    smtp_server TEXT NOT NULL DEFAULT 'mail.example.org',
    smtp_user TEXT NOT NULL DEFAULT 'ffplayout@example.org',
    smtp_password TEXT NOT NULL DEFAULT '',
    smtp_starttls INTEGER NOT NULL DEFAULT 0,
    smtp_port INTEGER NOT NULL DEFAULT 465,
    setup_completed INTEGER NOT NULL DEFAULT 1,
    notification_server TEXT NOT NULL DEFAULT '',
    notification_token TEXT NOT NULL DEFAULT ''
);

CREATE TABLE "auth_roles" (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);

CREATE TABLE channels (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    preview_url TEXT NOT NULL,
    extra_extensions TEXT NOT NULL DEFAULT 'jpg,jpeg,png',
    active INTEGER NOT NULL DEFAULT 0,
    public TEXT NOT NULL DEFAULT '/usr/share/ffplayout/public',
    playlists TEXT NOT NULL DEFAULT '/var/lib/ffplayout/playlists',
    storage TEXT NOT NULL DEFAULT '/var/lib/ffplayout/tv-media',
    last_date TEXT,
    time_shift REAL NOT NULL DEFAULT 0,
    timezone TEXT
);

CREATE TABLE "auth_user" (
    id INTEGER PRIMARY KEY,
    mail TEXT NOT NULL,
    username TEXT NOT NULL UNIQUE,
    password TEXT NOT NULL,
    role_id INTEGER NOT NULL DEFAULT 3,
    two_factor INTEGER NOT NULL DEFAULT 1,
    access_version INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (role_id) REFERENCES "auth_roles" (id) ON UPDATE SET NULL ON DELETE SET DEFAULT
);

CREATE TABLE "auth_user_channels" (
    id INTEGER PRIMARY KEY,
    channel_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    FOREIGN KEY (channel_id) REFERENCES channels (id) ON UPDATE CASCADE ON DELETE CASCADE,
    FOREIGN KEY (user_id) REFERENCES "auth_user" (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE "auth_refresh_tokens" (
    jti TEXT PRIMARY KEY,
    family_id TEXT NOT NULL,
    user_id INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    revoked_at INTEGER,
    replaced_by TEXT,
    FOREIGN KEY (user_id) REFERENCES "auth_user" (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config (
    id INTEGER PRIMARY KEY,
    channel_id INTEGER NOT NULL UNIQUE,
    program_format TEXT,
    FOREIGN KEY (channel_id) REFERENCES channels (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_general (
    config_id INTEGER PRIMARY KEY,
    stop_threshold REAL NOT NULL DEFAULT 11.0,
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_mail (
    config_id INTEGER PRIMARY KEY,
    subject TEXT NOT NULL DEFAULT 'Playout Error',
    recipient TEXT NOT NULL DEFAULT '',
    level TEXT NOT NULL DEFAULT 'ERROR',
    interval INTEGER NOT NULL DEFAULT 120,
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_notification (
    config_id INTEGER PRIMARY KEY,
    topic TEXT NOT NULL DEFAULT '',
    level TEXT NOT NULL DEFAULT 'FATAL',
    tags TEXT NOT NULL DEFAULT '',
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_logging (
    config_id INTEGER PRIMARY KEY,
    ffmpeg_level TEXT NOT NULL DEFAULT 'ERROR',
    ingest_level TEXT NOT NULL DEFAULT 'ERROR',
    detect_silence INTEGER NOT NULL DEFAULT 0,
    ignore_lines TEXT NOT NULL DEFAULT 'P sub_mb_type 4 out of range at;error while decoding MB;negative number of zero coeffs at;out of range intra chroma pred mode;non-existing SPS 0 referenced in buffering period',
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_processing (
    config_id INTEGER PRIMARY KEY,
    mode TEXT NOT NULL DEFAULT 'playlist',
    add_logo INTEGER NOT NULL DEFAULT 1,
    logo TEXT NOT NULL DEFAULT '00-assets/logo.png',
    logo_scale TEXT NOT NULL DEFAULT '',
    logo_opacity REAL NOT NULL DEFAULT 0.7,
    logo_position TEXT NOT NULL DEFAULT 'W-w-12:12',
    vtt_enable INTEGER NOT NULL DEFAULT 0,
    vtt_dummy TEXT DEFAULT '00-assets/dummy.vtt',
    vtt_name TEXT NOT NULL DEFAULT 'Subtitles',
    vtt_language TEXT NOT NULL DEFAULT 'en-US',
    vtt_default INTEGER NOT NULL DEFAULT 0,
    logo_high_quality INTEGER NOT NULL DEFAULT 1 CHECK (logo_high_quality IN (0, 1)),
    graphics_cache_mib INTEGER NOT NULL DEFAULT 128 CHECK (graphics_cache_mib BETWEEN 32 AND 1024),
    stream_copy BOOLEAN NOT NULL DEFAULT FALSE CHECK (stream_copy IN (0, 1)),
    stream_copy_audio_track INTEGER NOT NULL DEFAULT 1 CHECK (stream_copy_audio_track BETWEEN 1 AND 64),
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_audio (
    config_id INTEGER PRIMARY KEY,
    volume REAL NOT NULL DEFAULT 1.0,
    loudness_enable INTEGER NOT NULL DEFAULT 0,
    loudness_target_lufs REAL NOT NULL DEFAULT -23.0,
    loudness_dead_band_lu REAL NOT NULL DEFAULT 1.0,
    loudness_max_gain_db REAL NOT NULL DEFAULT 8.0,
    loudness_max_attenuation_db REAL NOT NULL DEFAULT -12.0,
    loudness_gain_up_db_per_second REAL NOT NULL DEFAULT 0.5,
    loudness_gain_down_db_per_second REAL NOT NULL DEFAULT 2.0,
    loudness_silence_gate_lufs REAL NOT NULL DEFAULT -60.0,
    loudness_true_peak_ceiling_dbtp REAL NOT NULL DEFAULT -1.0,
    program_layout TEXT NOT NULL DEFAULT 'stereo',
    loudness_scope TEXT NOT NULL DEFAULT 'all' CHECK (loudness_scope IN ('all', 'live', 'off')),
    compressor_ratio REAL NOT NULL DEFAULT 3.0,
    compressor_threshold_dbfs REAL NOT NULL DEFAULT -26.0,
    pause_threshold_dbfs REAL NOT NULL DEFAULT -55.0,
    compressor_attack_ms REAL NOT NULL DEFAULT 5.0,
    compressor_hold_ms REAL NOT NULL DEFAULT 100.0,
    compressor_release_ms REAL NOT NULL DEFAULT 1200.0,
    compressor_strong_release_ms REAL NOT NULL DEFAULT 500.0,
    compressor_knee_db REAL NOT NULL DEFAULT 6.0,
    pause_hold_ms REAL NOT NULL DEFAULT 300.0,
    pause_return_delay_ms REAL NOT NULL DEFAULT 2000.0,
    loudness_output_max_correction_db REAL NOT NULL DEFAULT 3.0,
    loudness_output_gain_up_db_per_second REAL NOT NULL DEFAULT 0.1,
    loudness_output_gain_down_db_per_second REAL NOT NULL DEFAULT 0.25,
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_playlist (
    config_id INTEGER PRIMARY KEY,
    day_start TEXT NOT NULL DEFAULT '05:59:25',
    length TEXT NOT NULL DEFAULT '24:00:00',
    infinit INTEGER NOT NULL DEFAULT 0,
    database INTEGER NOT NULL DEFAULT 0,
    public_epg INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_storage (
    config_id INTEGER PRIMARY KEY,
    filler TEXT NOT NULL DEFAULT 'filler/filler.mp4',
    extensions TEXT NOT NULL DEFAULT 'mp4;mkv;webm',
    shuffle INTEGER NOT NULL DEFAULT 1,
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_text_presets (
    id INTEGER PRIMARY KEY,
    config_id INTEGER NOT NULL,
    persistent INTEGER NOT NULL DEFAULT 0 CHECK (persistent IN (0, 1)),
    name TEXT NOT NULL,
    text TEXT NOT NULL,
    use_filename INTEGER NOT NULL DEFAULT 0,
    font_family TEXT NOT NULL DEFAULT 'DejaVu Sans',
    font_weight TEXT NOT NULL DEFAULT 'normal',
    filename_regex TEXT NOT NULL DEFAULT '^.+[/\\](.*)(.mp4|.mkv|.webm)$',
    position_x TEXT NOT NULL DEFAULT 'center',
    position_y TEXT NOT NULL DEFAULT 'end:72',
    font_size REAL NOT NULL DEFAULT 24.0,
    line_spacing REAL NOT NULL DEFAULT 4.0,
    text_color TEXT NOT NULL DEFAULT '#ffffff',
    text_opacity REAL NOT NULL DEFAULT 1.0,
    background_enabled INTEGER NOT NULL DEFAULT 0,
    background_color TEXT NOT NULL DEFAULT '#000000',
    background_opacity REAL NOT NULL DEFAULT 0.8,
    background_padding INTEGER NOT NULL DEFAULT 4,
    opacity REAL NOT NULL DEFAULT 1.0,
    scroll_direction TEXT NOT NULL DEFAULT 'none',
    scroll_speed INTEGER NOT NULL DEFAULT 100,
    scroll_repeat INTEGER NOT NULL DEFAULT -1,
    fade_in_seconds REAL NOT NULL DEFAULT 0.0,
    fade_out_seconds REAL NOT NULL DEFAULT 0.0,
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_task (
    config_id INTEGER PRIMARY KEY,
    enable INTEGER NOT NULL DEFAULT 0,
    path TEXT NOT NULL DEFAULT '',
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_output (
    id INTEGER PRIMARY KEY,
    config_id INTEGER NOT NULL,
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    name TEXT NOT NULL,
    hls_variants TEXT NOT NULL DEFAULT '',
    stream_url TEXT NOT NULL DEFAULT '',
    stream_type TEXT,
    stream_format TEXT,
    hls_playlist_name TEXT,
    hls_segment_duration INTEGER,
    hls_list_size INTEGER,
    desktop_fullscreen INTEGER NOT NULL DEFAULT 0,
    width INTEGER NOT NULL DEFAULT 1280,
    height INTEGER NOT NULL DEFAULT 720,
    fps REAL NOT NULL DEFAULT 25.0,
    video_codec TEXT,
    video_options TEXT NOT NULL DEFAULT '{}',
    audio_codec TEXT,
    audio_bitrate INTEGER,
    muxer_options TEXT NOT NULL DEFAULT '{}',
    audio_options TEXT NOT NULL DEFAULT '{}',
    protocol_options TEXT NOT NULL DEFAULT '{}',
    device_backend TEXT NOT NULL DEFAULT '',
    device_identifier TEXT NOT NULL DEFAULT '',
    device_options TEXT NOT NULL DEFAULT '{}',
    metadata_options TEXT NOT NULL DEFAULT '{}',
    priority INTEGER NOT NULL DEFAULT 1,
    configured BOOLEAN NOT NULL DEFAULT 0,
    label TEXT NOT NULL DEFAULT '',
    inherit_resolution BOOLEAN NOT NULL DEFAULT 0,
    share_encoding BOOLEAN NOT NULL DEFAULT 1,
    encoding_source_id INTEGER,
    encoding_variant TEXT NOT NULL DEFAULT '',
    public_moq BOOLEAN NOT NULL DEFAULT 0,
    forward_listener_id INTEGER REFERENCES config_live_input (id)
    DEFERRABLE INITIALLY DEFERRED,
    forward_mode TEXT NOT NULL DEFAULT 'auto' CHECK (forward_mode IN ('auto', 'copy', 'transcode')),
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_recording (
    config_id INTEGER PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL DEFAULT 'stream',
    source_output_id INTEGER,
    hls_variant TEXT NOT NULL DEFAULT '',
    path TEXT NOT NULL DEFAULT '/var/lib/ffplayout/recordings',
    segment_duration INTEGER NOT NULL DEFAULT 300,
    retention_days INTEGER NOT NULL DEFAULT 62,
    minimum_free_space_gb INTEGER NOT NULL DEFAULT 0,
    width INTEGER NOT NULL DEFAULT 0,
    height INTEGER NOT NULL DEFAULT 0,
    video_codec TEXT NOT NULL DEFAULT 'libx264',
    video_options TEXT NOT NULL DEFAULT '{"preset":"faster","rate_control":"crf","quality":"23","maxrate":"2400"}',
    audio_codec TEXT NOT NULL DEFAULT 'aac',
    audio_bitrate INTEGER NOT NULL DEFAULT 128,
    audio_options TEXT NOT NULL DEFAULT '{}',
    surround_audio INTEGER NOT NULL DEFAULT 0 CHECK (surround_audio IN (0, 1)),
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE,
    FOREIGN KEY (source_output_id) REFERENCES config_output (id) ON UPDATE CASCADE ON DELETE SET NULL
);

CREATE TABLE config_source (
    config_id INTEGER PRIMARY KEY,
    demuxer_options TEXT NOT NULL DEFAULT '{}',
    protocol_options TEXT NOT NULL DEFAULT '{}',
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_live_input (
    id INTEGER PRIMARY KEY,
    config_id INTEGER NOT NULL,
    priority INTEGER NOT NULL DEFAULT 0 CHECK (priority >= 0),
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    name TEXT NOT NULL DEFAULT '',
    backend TEXT NOT NULL,
    identifier TEXT NOT NULL DEFAULT '',
    options TEXT NOT NULL DEFAULT '{}',
    takeover_mode TEXT NOT NULL DEFAULT 'manual' CHECK (
        takeover_mode IN ('manual', 'external_trigger', 'signal_presence', 'connection', 'duration')
    ),
    signal_loss_grace_seconds REAL NOT NULL DEFAULT 5.0 CHECK (signal_loss_grace_seconds >= 0),
    max_duration_seconds REAL NOT NULL DEFAULT 0 CHECK (max_duration_seconds >= 0),
    demuxer_options TEXT NOT NULL DEFAULT '{}',
    idle_timeout_ms INTEGER NOT NULL DEFAULT 2000 CHECK (idle_timeout_ms BETWEEN 1 AND 4294967295),
    auto_takeover INTEGER NOT NULL DEFAULT 1 CHECK (auto_takeover IN (0, 1)),
    FOREIGN KEY (config_id) REFERENCES config (id) ON UPDATE CASCADE ON DELETE CASCADE
);

CREATE TABLE config_output_audio (
    id INTEGER PRIMARY KEY,
    output_id INTEGER NOT NULL,
    position INTEGER NOT NULL,
    source TEXT NOT NULL DEFAULT 'program',
    source_index INTEGER NOT NULL DEFAULT 0,
    title TEXT NOT NULL DEFAULT '',
    language TEXT NOT NULL DEFAULT '',
    default_track INTEGER NOT NULL DEFAULT 0 CHECK (default_track IN (0, 1)),
    channel_layout TEXT NOT NULL DEFAULT 'stereo',
    codec TEXT,
    bitrate INTEGER,
    encoder_options TEXT NOT NULL DEFAULT '{}',
    channel_map TEXT NOT NULL DEFAULT '{}',
    FOREIGN KEY (output_id) REFERENCES config_output (id) ON UPDATE CASCADE ON DELETE CASCADE,
    UNIQUE (output_id, position)
);

CREATE TABLE config_graphics_state (
    channel_id INTEGER PRIMARY KEY REFERENCES channels (id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)
);

CREATE TABLE config_graphics (
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    layer_id INTEGER NOT NULL CHECK (layer_id BETWEEN 0 AND 9007199254740991),
    name TEXT NOT NULL DEFAULT '',
    settings TEXT NOT NULL CHECK (json_valid (settings)),
    running INTEGER NOT NULL DEFAULT 0 CHECK (running IN (0, 1)),
    visible INTEGER NOT NULL DEFAULT 1 CHECK (visible IN (0, 1)),
    PRIMARY KEY (channel_id, layer_id)
);

CREATE TABLE config_graphics_schedule (
    channel_id INTEGER NOT NULL,
    layer_id INTEGER NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    appointment TEXT NOT NULL CHECK (
        json_valid (appointment)
        AND json_type (appointment) = 'object'
    ),
    PRIMARY KEY (channel_id, layer_id, position),
    FOREIGN KEY (channel_id, layer_id) REFERENCES config_graphics (channel_id, layer_id) ON DELETE CASCADE
);

CREATE INDEX auth_refresh_tokens_family_idx ON auth_refresh_tokens (family_id);

CREATE INDEX auth_refresh_tokens_expiry_idx ON auth_refresh_tokens (expires_at);

CREATE UNIQUE INDEX auth_user_channels_unique ON auth_user_channels (channel_id, user_id);

CREATE UNIQUE INDEX config_text_presets_one_persistent ON config_text_presets (config_id)
WHERE
    persistent = 1;

CREATE INDEX config_live_input_channel_order ON config_live_input (config_id, priority DESC, id);

CREATE UNIQUE INDEX config_output_audio_one_default ON config_output_audio (output_id)
WHERE
    default_track = 1;

CREATE INDEX config_output_active ON config_output (config_id, active, priority, id);

INSERT INTO
    "auth_roles" (id, name)
VALUES
    (1, 'global_admin'),
    (2, 'channel_admin'),
    (3, 'user'),
    (4, 'guest');

INSERT INTO
    "channels" (id, name, preview_url)
VALUES
    (1, 'Channel 1', 'http://127.0.0.1:8787/public/1/live/stream.m3u8');

INSERT INTO
    "config" (id, channel_id)
VALUES
    (1, 1);

INSERT INTO
    "config_general" (config_id)
VALUES
    (1);

INSERT INTO
    "config_mail" (config_id)
VALUES
    (1);

INSERT INTO
    "config_notification" (config_id)
VALUES
    (1);

INSERT INTO
    "config_logging" (config_id)
VALUES
    (1);

INSERT INTO
    "config_processing" (config_id)
VALUES
    (1);

INSERT INTO
    "config_audio" (config_id, loudness_enable)
VALUES
    (1, 1);

INSERT INTO
    "config_playlist" (config_id)
VALUES
    (1);

INSERT INTO
    "config_storage" (config_id)
VALUES
    (1);

INSERT INTO
    "config_text_presets" (
        id,
        config_id,
        name,
        text,
        use_filename,
        position_y,
        background_enabled,
        scroll_direction,
        fade_in_seconds,
        fade_out_seconds
    )
VALUES
    (
        1,
        1,
        'Default',
        'Welcome to ffplayout messenger!',
        0,
        'center',
        0,
        'none',
        0.0,
        0.0
    ),
    (
        2,
        1,
        'Bottom Text fade in',
        'The upcoming event will be delayed by a few minutes.',
        0,
        'end:72',
        1,
        'none',
        1.0,
        1.0
    ),
    (
        3,
        1,
        'Scrolling Text',
        'We have a very important announcement to make.',
        0,
        'end:72',
        1,
        'right_to_left',
        0.0,
        0.0
    ),
    (4, 1, 'Filename overlay', '', 1, 'end:72', 1, 'none', 0.0, 0.0);

INSERT INTO
    "config_task" (config_id)
VALUES
    (1);

INSERT INTO
    "config_output" (
        id,
        config_id,
        active,
        name,
        stream_url,
        stream_type,
        hls_playlist_name,
        hls_segment_duration,
        hls_list_size,
        video_codec,
        video_options,
        audio_codec,
        audio_bitrate,
        priority,
        configured
    )
VALUES
    (
        1,
        1,
        1,
        'hls',
        '',
        NULL,
        'stream',
        6,
        600,
        'libx264',
        '{"preset":"faster","rate_control":"crf","quality":"23","maxrate":"2400"}',
        'aac',
        128,
        0,
        1
    ),
    (
        2,
        1,
        0,
        'stream',
        'rtmp://127.0.0.1/live/stream',
        'rtmp',
        NULL,
        NULL,
        NULL,
        'libx264',
        '{"preset":"faster","rate_control":"crf","quality":"23","maxrate":"2400"}',
        'aac',
        128,
        1,
        0
    ),
    (3, 1, 0, 'desktop', '', NULL, NULL, NULL, NULL, NULL, '{}', NULL, NULL, 1, 0);

INSERT INTO
    "config_recording" (config_id, path)
VALUES
    (1, '/var/lib/ffplayout/recordings/1');

INSERT INTO
    "config_source" (config_id)
VALUES
    (1);

INSERT INTO
    "config_live_input" (id, config_id, priority, backend, identifier, takeover_mode)
VALUES
    (1, 1, 100, 'rtmp', 'rtmp://127.0.0.1:1936/live/stream', 'connection');

CREATE TRIGGER config_live_input_priority_insert
BEFORE INSERT ON config_live_input WHEN NEW.priority > 100
BEGIN
SELECT
    RAISE (
        ABORT,
        'live input priority must be between 0 and 100'
    );

END;

CREATE TRIGGER config_live_input_priority_update
BEFORE UPDATE OF priority ON config_live_input WHEN NEW.priority > 100
BEGIN
SELECT
    RAISE (
        ABORT,
        'live input priority must be between 0 and 100'
    );

END;

CREATE TRIGGER auth_user_access_version_on_insert
AFTER INSERT ON auth_user
BEGIN
UPDATE auth_user
SET
    access_version = random()
WHERE
    id = NEW.id;

END;

CREATE TRIGGER config_global_row_count
BEFORE INSERT ON config_global WHEN (
    SELECT
        COUNT(*)
    FROM
        config_global
) >= 1
BEGIN
SELECT
    RAISE (FAIL, 'Database is already initialized!');

END;

CREATE TABLE media_sources (
    id INTEGER PRIMARY KEY,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    path TEXT NOT NULL CHECK (length(trim(path)) > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    UNIQUE (channel_id, path)
);

-- Weekly template selectors retain series and category IDs after deletion.
CREATE TABLE media_series (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    name_key TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    UNIQUE (channel_id, name_key)
);

CREATE TABLE media_categories (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    name TEXT NOT NULL COLLATE NOCASE,
    ui_color TEXT NOT NULL,
    UNIQUE (channel_id, name)
);

CREATE TABLE media_files (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES media_sources (id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    duration_ms INTEGER CHECK (duration_ms >= 0),
    width INTEGER CHECK (width > 0),
    height INTEGER CHECK (height > 0),
    size_bytes INTEGER CHECK (size_bytes >= 0),
    file_hash TEXT NOT NULL CHECK (length(trim(file_hash)) > 0),
    thumbnail_path TEXT,
    sprite_vtt_path TEXT,
    metadata TEXT NOT NULL DEFAULT '{}' CHECK (
        json_valid (metadata)
        AND json_type (metadata) = 'object'
    ),
    description TEXT NOT NULL DEFAULT '',
    created_at INTEGER,
    modified_at INTEGER,
    updated_at INTEGER,
    missing_since INTEGER,
    validation_status TEXT NOT NULL DEFAULT 'unknown' CHECK (validation_status IN ('unknown', 'valid', 'issues')),
    series_id INTEGER REFERENCES media_series (id) ON DELETE SET NULL,
    category_id INTEGER REFERENCES media_categories (id) ON DELETE SET NULL,
    season INTEGER CHECK (season >= 0),
    episode INTEGER CHECK (episode >= 0),
    UNIQUE (source_id, filename)
);

CREATE INDEX idx_media_files_fingerprint ON media_files (file_hash, size_bytes);

CREATE INDEX idx_media_files_series ON media_files (series_id, season, episode);

CREATE INDEX idx_media_files_category ON media_files (category_id);

-- A single historical snapshot can be used by any number of scheduled clips.
CREATE TABLE media_archive (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    filename TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    duration_ms INTEGER,
    file_hash TEXT NOT NULL,
    size_bytes INTEGER,
    series_id INTEGER,
    series TEXT,
    category_id INTEGER,
    category TEXT,
    season INTEGER,
    episode INTEGER,
    attributes TEXT NOT NULL,
    created_at INTEGER,
    missing_since INTEGER NOT NULL,
    archived_at INTEGER NOT NULL
);

CREATE INDEX idx_media_archive_lookup ON media_archive (channel_id, path, filename, file_hash, size_bytes);

CREATE TABLE playlists (
    id INTEGER PRIMARY KEY,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    date TEXT NOT NULL,
    revision TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (channel_id, date)
);

CREATE TABLE schedule_templates (
    id INTEGER PRIMARY KEY,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    name TEXT NOT NULL COLLATE NOCASE,
    revision TEXT NOT NULL,
    slots TEXT NOT NULL CHECK (json_valid (slots)),
    UNIQUE (channel_id, name)
);

CREATE TABLE playout_airings (
    id TEXT PRIMARY KEY NOT NULL,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    broadcast_date TEXT NOT NULL,
    item_id TEXT NOT NULL,
    media_file_id INTEGER REFERENCES media_files (id) ON DELETE SET NULL,
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    outcome TEXT,
    media_archive_id INTEGER REFERENCES media_archive (id)
);

CREATE INDEX idx_airings_recent ON playout_airings (channel_id, broadcast_date, outcome);
CREATE INDEX idx_airings_media ON playout_airings (media_file_id);
CREATE INDEX idx_airings_archive ON playout_airings (media_archive_id);

CREATE TABLE playlist_blocks (
    playlist_id INTEGER NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    title TEXT NOT NULL,
    PRIMARY KEY (playlist_id, id)
);

CREATE TABLE playlist_items (
    playlist_id INTEGER NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    position INTEGER NOT NULL,
    block_id TEXT,
    media_file_id INTEGER REFERENCES media_files (id) ON DELETE SET NULL,
    audio_file_id INTEGER REFERENCES media_files (id) ON DELETE SET NULL,
    clip TEXT NOT NULL CHECK (json_valid (clip)),
    media_archive_id INTEGER REFERENCES media_archive (id),
    audio_archive_id INTEGER REFERENCES media_archive (id),
    PRIMARY KEY (playlist_id, id),
    UNIQUE (playlist_id, position),
    FOREIGN KEY (playlist_id, block_id) REFERENCES playlist_blocks (playlist_id, id)
);

CREATE INDEX idx_playlist_items_media ON playlist_items (media_file_id);
CREATE INDEX idx_playlist_items_audio ON playlist_items (audio_file_id);
CREATE INDEX idx_playlist_items_archive ON playlist_items (media_archive_id);
CREATE INDEX idx_playlist_items_audio_archive ON playlist_items (audio_archive_id);

CREATE TRIGGER playlist_catalog_move
AFTER UPDATE OF source_id, filename ON media_files
WHEN old.source_id <> new.source_id OR old.filename <> new.filename
BEGIN
    UPDATE playlists
    SET revision = lower(hex(randomblob(16)))
    WHERE id IN (
        SELECT playlist_id FROM playlist_items WHERE media_file_id = new.id OR audio_file_id = new.id
    );
END;


CREATE TABLE media_attributes (
    id INTEGER PRIMARY KEY,
    key TEXT NOT NULL UNIQUE CHECK (length(trim(key)) > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    input_type TEXT NOT NULL CHECK (
        input_type IN (
            'text',
            'textarea',
            'number',
            'date',
            'datetime-local',
            'time',
            'month',
            'week',
            'select',
            'multiselect',
            'checkbox',
            'radio',
            'range',
            'color',
            'email',
            'tel',
            'url',
            'search',
            'file',
            'hidden',
            'password'
        )
    ),
    options TEXT NOT NULL DEFAULT '{}' CHECK (
        json_valid (options)
        AND json_type (options) = 'object'
    )
);

CREATE TABLE media_file_attributes (
    id INTEGER PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES media_files (id) ON DELETE CASCADE,
    attribute_id INTEGER NOT NULL REFERENCES media_attributes (id) ON DELETE CASCADE,
    value TEXT NOT NULL DEFAULT 'null' CHECK (json_valid (value)),
    manual INTEGER NOT NULL DEFAULT 0,
    UNIQUE (file_id, attribute_id)
);

CREATE INDEX idx_media_file_attributes_attribute ON media_file_attributes (attribute_id);

CREATE TABLE media_attribute_types (
    id INTEGER PRIMARY KEY,
    key TEXT NOT NULL UNIQUE CHECK (length(trim(key)) > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    position INTEGER NOT NULL DEFAULT 0 CHECK (position >= 0),
    fields TEXT NOT NULL DEFAULT '[]' CHECK (
        json_valid (fields)
        AND json_type (fields) = 'array'
    )
);

CREATE TABLE media_attribute_entries (
    id INTEGER PRIMARY KEY,
    type_id INTEGER NOT NULL REFERENCES media_attribute_types (id) ON DELETE CASCADE,
    position INTEGER NOT NULL DEFAULT 0 CHECK (position >= 0),
    values_json TEXT NOT NULL DEFAULT '{}' CHECK (
        json_valid (values_json)
        AND json_type (values_json) = 'object'
    )
);

CREATE INDEX idx_media_attribute_entries_order ON media_attribute_entries (type_id, position, id);

CREATE TABLE media_file_attribute_entries (
    id INTEGER PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES media_files (id) ON DELETE CASCADE,
    entry_id INTEGER NOT NULL REFERENCES media_attribute_entries (id) ON DELETE CASCADE,
    UNIQUE (file_id, entry_id)
);

CREATE INDEX idx_media_file_attribute_entries_entry ON media_file_attribute_entries (entry_id);

CREATE TABLE config_media (
    channel_id INTEGER PRIMARY KEY REFERENCES channels (id) ON DELETE CASCADE,
    filename_rules TEXT NOT NULL DEFAULT '[]' CHECK (
        json_valid (filename_rules)
        AND json_type (filename_rules) = 'array'
    ),
    excluded_folders TEXT NOT NULL DEFAULT '[]' CHECK (
        json_valid (excluded_folders)
        AND json_type (excluded_folders) = 'array'
    )
);
