// The windows the settings open over themselves: a question before what is hard to take back,
// and a form that sends a change. Neither changes the address.

import { type ReactNode, useEffect, useRef, useState } from "react";

import { ApiError } from "./api";

/** What to say when a change was not made. The server's own words are not shown, as they may
 * quote what was sent. */
export function changeFailure(error: unknown): string {
	const status = error instanceof ApiError ? error.status : 0;
	switch (status) {
		case 400:
			return "받을 수 없는 값입니다.";
		case 403:
			return "바꿀 권한이 없습니다.";
		case 404:
			return "찾는 것이 없습니다.";
		case 409:
			return "그사이 바뀌어 바꾸지 못했습니다.";
		case 501:
			return "이 설치에서는 쓸 수 없습니다.";
		default:
			return "바꾸지 못했습니다.";
	}
}

/** A window over the screen with a form: `send` is what submitting it does, after which it
 * closes; a `send` that fails leaves it open and says why. */
export function Dialog({
	title,
	action,
	send,
	onClose,
	children,
}: {
	title: string;
	/** The submit button's word. */
	action: string;
	send: (form: FormData) => Promise<void>;
	onClose: () => void;
	children: ReactNode;
}) {
	const dialog = useRef<HTMLDialogElement>(null);
	const [failure, setFailure] = useState<string | null>(null);
	const [sending, setSending] = useState(false);
	useEffect(() => dialog.current?.showModal(), []);
	return (
		<dialog
			ref={dialog}
			className="set-dialog"
			aria-label={title}
			onClose={onClose}
		>
			{/* `post` so that a value never reaches an address, should the script not run. */}
			<form
				method="post"
				onSubmit={async (event) => {
					event.preventDefault();
					setSending(true);
					setFailure(null);
					try {
						await send(new FormData(event.currentTarget));
						onClose();
					} catch (error) {
						setFailure(changeFailure(error));
						setSending(false);
					}
				}}
			>
				<h2>{title}</h2>
				{children}
				{failure && <p role="alert">{failure}</p>}
				<div className="actions">
					<button type="button" className="button" onClick={onClose}>
						취소
					</button>
					<button type="submit" className="button primary" disabled={sending}>
						{action}
					</button>
				</div>
			</form>
		</dialog>
	);
}
