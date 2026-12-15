-- Coarse error class of the last failure (never free text, NFR-08).
ALTER TABLE jobs ADD COLUMN last_error_class TEXT;
