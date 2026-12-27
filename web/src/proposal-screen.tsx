import { type Api, ApiError } from "./api";
import { ChangeScreen } from "./change-screen";
import { Conflicts } from "./changes-screen";
import { about, lastDurations } from "./durations";
import { Problem, problemText } from "./problem";
import { proposalPlan, proposals } from "./proposals";
import { RepoTabs } from "./repo-tabs";
import { proposalHref } from "./route";
import { useLoad } from "./use-load";

/** One open proposal: its difference, what it conflicts on and the checks landing it runs. */
export function ProposalScreen({
	api,
	org,
	repo,
	name,
	file,
	now,
}: {
	api: Api;
	org: string;
	repo: string;
	name: string;
	file: string | null;
	now: number;
}) {
	const open = useLoad(`proposals:${org}/${repo}`, () =>
		proposals(api, org, repo),
	);
	if (open.kind === "failed") {
		return <Problem error={open.error} />;
	}
	const proposal =
		open.kind === "ready"
			? open.value.find((each) => each.name === name)
			: undefined;
	if (!proposal) {
		return (
			<>
				<RepoTabs api={api} org={org} repo={repo} current="changes" />
				{open.kind === "ready" && (
					<main className="notice">
						<h1>열린 변경이 아닙니다.</h1>
					</main>
				)}
			</>
		);
	}
	return (
		<ChangeScreen
			key={proposal.changeset}
			api={api}
			org={org}
			repo={repo}
			id={proposal.changeset}
			file={file}
			now={now}
			proposal={{
				href: (path) => proposalHref(org, repo, name, path),
				conflicts: <Conflicts conflicts={proposal.conflicts} />,
				aside: (
					<>
						{proposal.conflicts && proposal.conflicts.length > 0 && (
							<section>
								<h2>겹치는 파일</h2>
								<ul>
									{proposal.conflicts.map((path) => (
										<li key={path}>{path}</li>
									))}
								</ul>
							</section>
						)}
						<Planned
							api={api}
							org={org}
							repo={repo}
							name={name}
							changeset={proposal.changeset}
						/>
					</>
				),
			}}
		/>
	);
}

/** What to say where the server makes no plan. */
export function planProblem(error: unknown): string {
	if (error instanceof ApiError && error.status === 409) {
		return "main과 겹쳐 합치면 도는 검사를 알 수 없습니다.";
	}
	if (error instanceof ApiError && error.status === 422) {
		return "검사 설정을 읽지 못했습니다.";
	}
	return problemText(error);
}

/** What the plan says will become of each check. */
const OUTCOMES = { cached: "이미 통과", unknown: "알 수 없음" };

/** The checks landing the proposal would run, each with the time it last took. */
function Planned({
	api,
	org,
	repo,
	name,
	changeset,
}: {
	api: Api;
	org: string;
	repo: string;
	name: string;
	changeset: string;
}) {
	// The web role forwards no path with an encoded `/`, which such a name's route has.
	const unasked = name.includes("/");
	const plan = useLoad(`plan:${org}/${repo}@${changeset}`, async () =>
		unasked ? [] : proposalPlan(api, org, repo, name),
	);
	const names =
		plan.kind === "ready" ? plan.value.map((check) => check.name) : [];
	const times = useLoad(`times:${org}/${repo}@${names.join()}`, () =>
		lastDurations(api, org, repo, names),
	);
	if (unasked) {
		return <p className="muted">이 변경의 검사는 아직 볼 수 없습니다.</p>;
	}
	if (plan.kind === "failed") {
		return <p className="muted">{planProblem(plan.error)}</p>;
	}
	if (plan.kind !== "ready" || plan.value.length === 0) {
		return null;
	}
	return (
		<section>
			<h2>합치면 도는 검사</h2>
			<ul className="planned">
				{plan.value.map((check) => {
					const took =
						times.kind === "ready" ? times.value.get(check.name) : undefined;
					return (
						<li key={check.name}>
							<span className="ring" aria-hidden="true" />
							{check.name}
							<small>
								{check.outcome === "cached"
									? OUTCOMES.cached
									: check.outcome === null
										? OUTCOMES.unknown
										: took !== undefined && about(took)}
							</small>
						</li>
					);
				})}
			</ul>
			<p className="muted">실패하면 자동으로 되돌립니다</p>
		</section>
	);
}
