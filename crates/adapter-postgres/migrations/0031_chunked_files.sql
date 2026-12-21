-- ADR 0082: a file above 8 MiB is a chunked file, whose content is its chunk list's address. The
-- run tables hold the same kinds without a check.
alter table draft_changes
    drop constraint draft_changes_kind_check,
    add constraint draft_changes_kind_check
        check (kind in ('deletion', 'regular', 'executable', 'chunked', 'chunked_executable'));
