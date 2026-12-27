import { useAuthorName } from "./author";
import type { By } from "./data";

/** Who made a change, by the short name. Where that stands for a longer text, the text shows
 * on hover and on focus, and assistive technology reads it. */
export function AuthorName({ by }: { by: By }) {
	const name = useAuthorName(by);
	if (!name) {
		return null;
	}
	if (name.short === name.full) {
		return <b className="author">{name.short}</b>;
	}
	return (
		// biome-ignore lint/a11y/noNoninteractiveTabindex: the keyboard reaches the whole text by focusing the name.
		<b className="author" tabIndex={0} title={name.full}>
			<span className="short" aria-hidden="true">
				{name.short}
			</span>
			<span className="full">{name.full}</span>
		</b>
	);
}
