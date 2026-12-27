import type { Changeset } from "./data";

/** What a change's checks came to, as a dot and a word; nothing where no check applies. */
export function statusOf(
	checks: Changeset["checks"],
): { tone: "ok" | "bad" | "go"; label: string } | null {
	if (checks.reverted) {
		return { tone: "bad", label: "되돌림" };
	}
	switch (checks.state) {
		case "passed":
			return { tone: "ok", label: "통과" };
		case "failed":
			return { tone: "bad", label: "실패" };
		case "running":
			return { tone: "go", label: "검사 중" };
		case "none":
			return null;
	}
}

/** The dot of a status. Its word is read by assistive technology where `hidden` words it. */
export function Dot({
	tone,
	hidden,
}: {
	tone: "ok" | "bad" | "go";
	hidden?: string;
}) {
	return (
		<span className={`dot ${tone}`} title={hidden}>
			{hidden && <span className="visually-hidden">{hidden}</span>}
		</span>
	);
}
