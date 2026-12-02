-- Local Piper is now the default first rung of the speech ladder: it is free,
-- offline, and never waits on a cloud key. The hosted pool/settings only speak
-- when Piper is missing or fails. Flip this back to 'false' to restore the
-- hosted-first order. Blank values from older installs are treated as false by
-- get_bool, so they are explicitly filled in here.
UPDATE settings
SET value = 'true',
    description = 'Local Piper speaks first (default): the hosted voices (role="tts" pool models, tts.* settings) only get a reply when Piper is not installed or fails to synthesize. Set to false to restore the hosted-first order (pool → tts.* → Piper). The dashboard''s optional on-device engine, when running, always speaks before any of these.'
WHERE key = 'tts.prefer_local' AND (value = '' OR value IS NULL);

UPDATE settings
SET description = 'Local Piper speaks first (default): the hosted voices (role="tts" pool models, tts.* settings) only get a reply when Piper is not installed or fails to synthesize. Set to false to restore the hosted-first order (pool → tts.* → Piper). The dashboard''s optional on-device engine, when running, always speaks before any of these.'
WHERE key = 'tts.prefer_local';
