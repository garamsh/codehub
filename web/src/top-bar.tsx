import { useState } from "react";

import type { Session } from "./session";

/** The organisation a screen's path names, `/orgs/{org}/...`, or null on a path naming none or
 * one whose name is not percent-encoded text. */
export function organisationOf(path: string): string | null {
	const [, first, org] = path.split("/");
	if (first !== "orgs" || !org) {
		return null;
	}
	try {
		return decodeURIComponent(org);
	} catch {
		return null;
	}
}

/** The bar over every screen: the mark, the organisation, the garam link and the person. */
export function TopBar({
	session,
	organisation,
	onLogout,
}: {
	session: Session;
	organisation: string | null;
	onLogout: () => void;
}) {
	return (
		<header className="top-bar">
			<a className="mark" href="/">
				<svg
					width="18"
					height="18"
					viewBox="0 0 24 24"
					fill="none"
					stroke="currentColor"
					strokeWidth="2.4"
					strokeLinecap="round"
					strokeLinejoin="round"
					role="img"
					aria-label="codehub"
				>
					<path d="M8 6l-5 6 5 6M16 6l5 6-5 6" />
				</svg>
			</a>
			{organisation && <span className="organisation">{organisation}</span>}
			<div className="end">
				{session.garamUrl && (
					<a className="garam" href={session.garamUrl} rel="noreferrer">
						<svg
							width="16"
							height="16"
							viewBox="0 0 24 24"
							fill="none"
							stroke="currentColor"
							strokeWidth="1.7"
							strokeLinecap="round"
							strokeLinejoin="round"
							aria-hidden="true"
						>
							<path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" />
						</svg>
						garam
					</a>
				)}
				<Person name={session.name} onLogout={onLogout} />
			</div>
		</header>
	);
}

/** The person signed in, shown by the first letter of their name, with a menu that signs out. */
function Person({ name, onLogout }: { name: string; onLogout: () => void }) {
	const [open, setOpen] = useState(false);
	return (
		<div className="person">
			<button
				type="button"
				className="initial"
				aria-label={name}
				aria-expanded={open}
				onClick={() => setOpen(!open)}
			>
				{Array.from(name)[0]?.toUpperCase()}
			</button>
			{open && (
				<div className="menu">
					<div className="name">{name}</div>
					<button type="button" onClick={onLogout}>
						로그아웃
					</button>
				</div>
			)}
		</div>
	);
}
