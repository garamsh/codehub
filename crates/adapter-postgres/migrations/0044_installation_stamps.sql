-- The stamps of the object store's mark (issue #468). `stamp` is the one the mark was last known to
-- hold, and `next_stamp` the one a check recorded before it wrote it to the mark: a check cut short
-- between the two still finds the mark holding one of them. Each is 32 lowercase hexadecimal
-- digits, and null before the first check.
-- Expand-only: new nullable columns, which the previous version neither reads nor writes.
alter table installation
    add column stamp text check (stamp ~ '^[0-9a-f]{32}$'),
    add column next_stamp text check (next_stamp ~ '^[0-9a-f]{32}$');
