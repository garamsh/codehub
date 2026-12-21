-- ADR 0107: a symbolic link is a file kind of its own, never chunked, whose content is its
-- target. The run tables hold the same kinds without a check. The constraint is added without
-- scanning the table and validated after, under a bounded lock wait.
set local lock_timeout = '5s';

alter table draft_changes drop constraint draft_changes_kind_check;
alter table draft_changes add constraint draft_changes_kind_check
    check (kind in ('deletion', 'regular', 'executable', 'chunked', 'chunked_executable', 'symlink'))
    not valid;
alter table draft_changes validate constraint draft_changes_kind_check;
