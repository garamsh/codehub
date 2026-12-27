// What a repository's jobs run with and on: its secrets by name, and the runners of the
// pools that take its jobs.

import { useState } from "react";

import { ago } from "./ago";
import type { Api } from "./api";
import { Icon } from "./icons";
import { Popover } from "./popover";
import {
	type Computers,
	change,
	type Runner,
	runnerName,
	runnerState,
	type Secret,
	secretPath,
} from "./settings";
import { Dialog } from "./settings-dialog";
import { SectionHead } from "./settings-section";

/** When a value was set, in words: "3일 전에 바꿈", "어제 바꿈". */
export function changedWords(at: number, now: number): string {
	const when = ago(at, now);
	return when.endsWith("전") ? `${when}에 바꿈` : `${when} 바꿈`;
}

export function SecretsSection({
	api,
	org,
	repo,
	secrets,
	now,
	changed,
}: {
	api: Api;
	org: string;
	repo: string;
	secrets: Secret[];
	now: number;
	changed: () => void;
}) {
	// The secret whose value is being set: an empty name for a new one.
	const [setting, setSetting] = useState<string | null>(null);
	const [removing, setRemoving] = useState<string | null>(null);
	return (
		<section id="secrets" aria-labelledby="secrets-title">
			<SectionHead
				id="secrets"
				title="검사에 쓰는 비밀 값"
				action="더하기"
				onAction={() => setSetting("")}
			/>
			{secrets.length === 0 ? (
				<p className="box empty">비밀 값이 없습니다.</p>
			) : (
				<ul className="box set-rows">
					{secrets.map((secret) => (
						<li key={secret.name}>
							<Icon name="key" size={18} />
							<span className="set-name">{secret.name}</span>
							{secret.updated !== null && (
								<small>{changedWords(secret.updated, now)}</small>
							)}
							<Popover
								className="set-more"
								closes
								label={`${secret.name} 더 보기`}
								button={<Icon name="dots" size={16} />}
							>
								<button type="button" onClick={() => setSetting(secret.name)}>
									값 바꾸기
								</button>
								<button type="button" onClick={() => setRemoving(secret.name)}>
									빼기
								</button>
							</Popover>
						</li>
					))}
				</ul>
			)}
			{setting !== null && (
				<Dialog
					title={setting ? `${setting} 값 바꾸기` : "비밀 값 더하기"}
					action={setting ? "바꾸기" : "더하기"}
					onClose={() => setSetting(null)}
					send={async (form) => {
						const name = setting || String(form.get("name"));
						try {
							await change(api, "PUT", secretPath(org, repo, name), {
								value: String(form.get("value")),
							});
						} finally {
							changed();
						}
					}}
				>
					{!setting && (
						<label>
							이름
							<input
								name="name"
								required
								autoComplete="off"
								spellCheck={false}
							/>
						</label>
					)}
					<label>
						값
						{/* A text area keeps a value's line breaks; its letters are masked. */}
						<textarea
							name="value"
							className="set-value"
							required
							rows={3}
							autoComplete="off"
							spellCheck={false}
						/>
					</label>
					<p className="muted">넣은 값은 다시 볼 수 없습니다.</p>
				</Dialog>
			)}
			{removing !== null && (
				<Dialog
					title={`${removing} 빼기`}
					action="빼기"
					onClose={() => setRemoving(null)}
					send={async () => {
						try {
							await change(api, "DELETE", secretPath(org, repo, removing));
						} finally {
							changed();
						}
					}}
				>
					<p>이 값을 쓰는 검사는 다음부터 값을 받지 못합니다.</p>
				</Dialog>
			)}
		</section>
	);
}

export function ComputersSection({
	api,
	org,
	repo,
	computers,
	now,
	changed,
}: {
	api: Api;
	org: string;
	repo: string;
	computers: Computers;
	now: number;
	changed: () => void;
}) {
	const [connecting, setConnecting] = useState(false);
	return (
		<section id="runners" aria-labelledby="runners-title">
			<SectionHead
				id="runners"
				title="검사를 돌리는 컴퓨터"
				action="연결"
				onAction={() => setConnecting(true)}
			/>
			{computers.runners.length === 0 ? (
				<p className="box empty">연결한 컴퓨터가 없습니다.</p>
			) : (
				<ul className="box set-rows">
					{computers.runners.map((runner) => (
						<RunnerRow
							key={runner.id}
							api={api}
							org={org}
							runner={runner}
							now={now}
							changed={changed}
						/>
					))}
				</ul>
			)}
			{connecting && (
				<Dialog
					title="컴퓨터 연결"
					action="연결"
					onClose={() => setConnecting(false)}
					send={async (form) => {
						const who = String(form.get("who")).trim();
						const pool = String(form.get("pool"));
						try {
							await change(
								api,
								"POST",
								`orgs/${encodeURIComponent(org)}/runners`,
								{
									...(who.startsWith("spiffe://")
										? { spiffe_id: who }
										: { principal: who }),
									labels: String(form.get("labels"))
										.split(",")
										.map((label) => label.trim())
										.filter(Boolean),
									...(pool === "" ? { repository: repo } : { pool }),
								},
							);
						} finally {
							changed();
						}
					}}
				>
					<label>
						실행기의 id 또는 SPIFFE ID
						<input name="who" required autoComplete="off" spellCheck={false} />
					</label>
					<label>
						라벨 (쉼표로 나눔)
						<input name="labels" autoComplete="off" spellCheck={false} />
					</label>
					<label>
						맡길 일
						<select name="pool">
							<option value="">이 저장소의 일만</option>
							{computers.pools.map((pool) => (
								<option key={pool} value={pool}>
									풀 {pool}
								</option>
							))}
						</select>
					</label>
				</Dialog>
			)}
		</section>
	);
}

function RunnerRow({
	api,
	org,
	runner,
	now,
	changed,
}: {
	api: Api;
	org: string;
	runner: Runner;
	now: number;
	changed: () => void;
}) {
	const [removing, setRemoving] = useState(false);
	const state = runnerState(runner, now);
	const name = runnerName(runner);
	return (
		<li>
			<Icon name="computer" size={18} />
			<span className="set-name">{name}</span>
			{state.tone && <span className={`dot ${state.tone}`} />}
			<small>
				{state.words}
				{state.silentSince !== null && ` ${ago(state.silentSince, now)}`}
			</small>
			<Popover
				className="set-more"
				closes
				label={`${name} 더 보기`}
				button={<Icon name="dots" size={16} />}
			>
				<button type="button" onClick={() => setRemoving(true)}>
					빼기
				</button>
			</Popover>
			{removing && (
				<Dialog
					title={`${name} 빼기`}
					action="빼기"
					onClose={() => setRemoving(false)}
					send={async () => {
						try {
							await change(
								api,
								"DELETE",
								`orgs/${encodeURIComponent(org)}/runners/${runner.id}`,
							);
						} finally {
							changed();
						}
					}}
				>
					<p>이 등록으로는 더는 검사를 가져가지 못합니다.</p>
				</Dialog>
			)}
		</li>
	);
}
