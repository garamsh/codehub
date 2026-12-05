-- Every claim of a job or run issues a job token (ADR 0077), of which only the SHA-256 is kept.
-- `reported_by_job` marks the one its own agent ended, whose runner is then told so on heartbeat.
-- The trigger drops the hash whenever the row stops running, so that a replica of the previous
-- version, which knows neither column, cannot leave a token alive across a requeue.
set local lock_timeout = '5s';

alter table jobs
    add column token_hash bytea check (token_hash is null or length(token_hash) = 32),
    add column reported_by_job boolean not null default false;

alter table runs
    add column token_hash bytea check (token_hash is null or length(token_hash) = 32),
    add column reported_by_job boolean not null default false;

create function drop_job_token() returns trigger language plpgsql as $$
begin
    if new.state <> 'running' then
        new.token_hash := null;
    end if;
    return new;
end
$$;

create trigger jobs_drop_token before update on jobs
    for each row execute function drop_job_token();

create trigger runs_drop_token before update on runs
    for each row execute function drop_job_token();
