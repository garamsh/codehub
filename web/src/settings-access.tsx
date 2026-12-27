// Who may use a repository and whether everyone may read it.

import { useContext, useState } from "react";

import type { Api } from "./api";
import { authorName, ViewerContext } from "./author";
import { repoPath } from "./data";
import { Face } from "./face";
import { Icon } from "./icons";
import { Popover } from "./popover";
import {
	type Access,
	change,
	changeOfLevel,
	type Grant,
	giveGrant,
	grantWords,
	type Holder,
	type Holding,
	type Identity,
	LEVEL_WORDS,
	type Level,
	levelOf,
	levels,
	takeGrant,
} from "./settings";
import { Dialog } from "./settings-dialog";
import { SectionHead } from "./settings-section";

/** The author a principal's identity stands for, as the name rule reads it. */
function byOf(principal: string, identities: Identity[]) {
	const [first] = identities;
	return {
		author: first ? `${first.issuer} ${first.subject}` : principal,
		actor: null,
	};
}

/** A principal's face and shown name. */
function Who({
	principal,
	identities,
}: {
	principal: string;
	identities: Identity[];
}) {
	const by = byOf(principal, identities);
	const name = authorName(by, useContext(ViewerContext));
	const whole = identities
		.map((each) => `${each.issuer} ${each.subject}`)
		.join("\n");
	return (
		<>
			<Face by={by} />
			<span className="set-who" title={whole || principal}>
				{name?.short ?? principal}
			</span>
		</>
	);
}

export function AccessSection({
	api,
	org,
	repo,
	access,
	changed,
}: {
	api: Api;
	org: string;
	repo: string;
	access: Access;
	/** Says that a change was made, or tried, so that what is shown is read again. */
	changed: () => void;
}) {
	const [adding, setAdding] = useState(false);
	const viewer = useContext(ViewerContext);
	const admins = access.members.filter((member) => member.admin);
	const holders = access.holders.filter(
		(holder) =>
			holder.kind === "team" ||
			!admins.some((admin) => admin.principal === holder.principal),
	);
	// An admin already holds everything, and who is listed is given another level there.
	const people = access.members.filter(
		(member) =>
			!member.admin &&
			!holders.some(
				(holder) =>
					holder.kind === "principal" && holder.principal === member.principal,
			),
	);
	const teams = access.teams.filter(
		(team) =>
			!holders.some(
				(holder) => holder.kind === "team" && holder.team === team.name,
			),
	);
	return (
		<section id="access" aria-labelledby="access-title">
			<SectionHead
				id="access"
				title="누가 쓸 수 있나"
				action="더하기"
				onAction={() => setAdding(true)}
			/>
			<ul className="box set-rows">
				{admins.map((admin) => (
					<li key={admin.principal}>
						<Who principal={admin.principal} identities={admin.identities} />
						<span className="set-kind">사람</span>
						<span className="set-fixed">관리</span>
						<span className="set-more" />
					</li>
				))}
				{holders.map((holder) => (
					<HolderRow
						key={
							holder.kind === "team" ? `team:${holder.team}` : holder.principal
						}
						api={api}
						org={org}
						repo={repo}
						holder={holder}
						changed={changed}
					/>
				))}
			</ul>
			{adding && (
				<Dialog
					title="권한 더하기"
					action="더하기"
					onClose={() => setAdding(false)}
					send={async (form) => {
						const chosen = String(form.get("who"));
						const level = String(form.get("level")) as Level;
						const to: Holding = chosen.startsWith("team:")
							? { team: chosen.slice("team:".length) }
							: { principal: chosen };
						try {
							for (const grant of changeOfLevel([], level, "").add) {
								await giveGrant(api, org, repo, to, grant);
							}
						} finally {
							changed();
						}
					}}
				>
					<label>
						누구에게
						<select name="who" required>
							{people.map((member) => (
								<option key={member.principal} value={member.principal}>
									{authorName(byOf(member.principal, member.identities), viewer)
										?.short ?? member.principal}
								</option>
							))}
							{teams.map((team) => (
								<option key={team.name} value={`team:${team.name}`}>
									{team.name} (팀, {team.members}명)
								</option>
							))}
						</select>
					</label>
					<label>
						할 수 있는 일
						<select name="level">
							{levels("").map((level) => (
								<option key={level} value={level}>
									{LEVEL_WORDS[level]}
								</option>
							))}
						</select>
					</label>
				</Dialog>
			)}
		</section>
	);
}

function HolderRow({
	api,
	org,
	repo,
	holder,
	changed,
}: {
	api: Api;
	org: string;
	repo: string;
	holder: Holder;
	changed: () => void;
}) {
	const [removing, setRemoving] = useState(false);
	const [failure, setFailure] = useState<unknown>(null);
	const holding: Holding =
		holder.kind === "team"
			? { team: holder.team }
			: { principal: holder.principal };
	const at = levelOf(holder.grants);
	const take = async (grants: Grant[]) => {
		for (const grant of grants) {
			await takeGrant(api, org, repo, holding, grant);
		}
	};
	const set = async (level: Level, prefix: string) => {
		setFailure(null);
		const { add, take: gone } = changeOfLevel(holder.grants, level, prefix);
		try {
			// Given before taken, so that the holder is never left with less than either level.
			for (const grant of add) {
				await giveGrant(api, org, repo, holding, grant);
			}
			await take(gone);
		} catch (error) {
			setFailure(error);
		}
		changed();
	};
	const name = holder.kind === "team" ? holder.team : null;
	const kind = holder.kind === "team" ? `팀, ${holder.members}명` : "사람";
	return (
		<li>
			{holder.kind === "team" ? (
				<>
					<span className="face" aria-hidden="true">
						{Array.from(holder.team)[0]?.toUpperCase()}
					</span>
					<span className="set-who">{holder.team}</span>
				</>
			) : (
				<Who principal={holder.principal} identities={holder.identities} />
			)}
			<span className="set-kind">
				{kind}
				{at?.prefix && <span className="set-path">{at.prefix}</span>}
				{failure !== null && <span role="alert">바꾸지 못했습니다.</span>}
			</span>
			{at ? (
				<Popover
					className="button"
					closes
					button={
						<>
							{LEVEL_WORDS[at.level]}
							<Icon name="chevron" size={13} />
						</>
					}
				>
					{levels(at.prefix).map((level) => (
						<button
							key={level}
							type="button"
							aria-pressed={level === at.level}
							onClick={() => void set(level, at.prefix)}
						>
							{LEVEL_WORDS[level]}
						</button>
					))}
				</Popover>
			) : (
				<span className="set-fixed">{grantWords(holder.grants)}</span>
			)}
			<Popover
				className="set-more"
				closes
				label={name ? `${name} 더 보기` : "더 보기"}
				button={<Icon name="dots" size={16} />}
			>
				<button type="button" onClick={() => setRemoving(true)}>
					빼기
				</button>
			</Popover>
			{removing && (
				<Dialog
					title="권한 빼기"
					action="빼기"
					onClose={() => setRemoving(false)}
					send={async () => {
						try {
							await take(holder.grants);
						} finally {
							changed();
						}
					}}
				>
					<p>이 저장소에 준 권한을 모두 뺍니다.</p>
				</Dialog>
			)}
		</li>
	);
}

export function PublicSection({
	api,
	org,
	repo,
	open,
	changed,
}: {
	api: Api;
	org: string;
	repo: string;
	/** Whether everyone may read the repository. */
	open: boolean;
	changed: () => void;
}) {
	const [asking, setAsking] = useState(false);
	const [failed, setFailed] = useState(false);
	const path = `${repoPath(org, repo)}/public`;
	return (
		<section id="public" aria-labelledby="public-title">
			<SectionHead id="public" title="공개" />
			<div className="box set-rows">
				<div className="set-public">
					<Icon name={open ? "globe" : "lock"} size={18} />
					<span className="set-about">
						<span id="public-switch">누구나 읽기</span>
						<small>조직 밖의 사람도 코드를 볼 수 있습니다</small>
						{failed && <span role="alert">바꾸지 못했습니다.</span>}
					</span>
					<button
						type="button"
						role="switch"
						className="set-switch"
						aria-checked={open}
						aria-labelledby="public-switch"
						onClick={async () => {
							if (!open) {
								setAsking(true);
								return;
							}
							setFailed(false);
							try {
								await change(api, "DELETE", path);
							} catch {
								setFailed(true);
							}
							changed();
						}}
					/>
				</div>
			</div>
			{asking && (
				<Dialog
					title="누구나 읽게 바꾸기"
					action="바꾸기"
					onClose={() => setAsking(false)}
					send={async () => {
						try {
							await change(api, "PUT", path);
						} finally {
							changed();
						}
					}}
				>
					<p>로그인한 누구나 이 저장소의 코드와 기록을 볼 수 있게 됩니다.</p>
				</Dialog>
			)}
		</section>
	);
}
