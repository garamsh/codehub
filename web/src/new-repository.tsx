import { useState } from "react";

import { type Api, apiError } from "./api";

/** The form that creates a repository of the organisation. */
export function NewRepository({
	api,
	org,
	onCreated,
	onClose,
}: {
	api: Api;
	org: string;
	onCreated: (name: string) => void;
	onClose: () => void;
}) {
	const [name, setName] = useState("");
	const [description, setDescription] = useState("");
	const [failure, setFailure] = useState<string | null>(null);
	const [sending, setSending] = useState(false);
	return (
		<form
			className="box new-repository"
			aria-label="새 저장소"
			onKeyDown={(event) => {
				if (event.key === "Escape") {
					onClose();
				}
			}}
			onSubmit={async (event) => {
				event.preventDefault();
				setSending(true);
				setFailure(null);
				try {
					const answer = await api(`orgs/${encodeURIComponent(org)}/repos`, {
						method: "POST",
						headers: { "content-type": "application/json" },
						body: JSON.stringify({ name, description }),
					});
					if (answer.ok) {
						onCreated(name);
						return;
					}
					setFailure(createFailure((await apiError(answer)).status));
				} catch {
					setFailure(createFailure(0));
				}
				setSending(false);
			}}
		>
			<label>
				이름
				<input
					// biome-ignore lint/a11y/noAutofocus: the form opens at the person's ask.
					autoFocus
					required
					pattern="[a-z0-9][a-z0-9\-]{0,62}"
					title="영문 소문자, 숫자, -"
					value={name}
					onChange={(event) => setName(event.target.value)}
				/>
			</label>
			<label>
				소개
				<input
					value={description}
					onChange={(event) => setDescription(event.target.value)}
				/>
			</label>
			{failure && <p role="alert">{failure}</p>}
			<div className="actions">
				<button type="button" className="button" onClick={onClose}>
					취소
				</button>
				<button type="submit" className="button primary" disabled={sending}>
					만들기
				</button>
			</div>
		</form>
	);
}

/** What to say when creating a repository answers `status`. */
export function createFailure(status: number): string {
	switch (status) {
		case 403:
			return "조직 관리자만 만들 수 있습니다.";
		case 409:
			return "같은 이름의 저장소가 있습니다.";
		default:
			return "만들지 못했습니다.";
	}
}
