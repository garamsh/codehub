import "./counts.css";

/** The lines added and removed, where the server counts them. */
export function Counts({
	added,
	removed,
}: {
	added: number | null;
	removed: number | null;
}) {
	return (
		<span className="counts">
			{added !== null && <span className="added">+{added}</span>}
			{removed !== null && <span className="removed">-{removed}</span>}
		</span>
	);
}
