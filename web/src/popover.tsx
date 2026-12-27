import { type ReactNode, useState } from "react";

/** A button that opens a panel under it, closed by Escape or by focus leaving both. */
export function Popover({
	className,
	label,
	button,
	children,
}: {
	className: string;
	label?: string;
	button: ReactNode;
	children: ReactNode;
}) {
	const [open, setOpen] = useState(false);
	return (
		// biome-ignore lint/a11y/noStaticElementInteractions: it only hears its own controls' keys and focus.
		<div
			className="popover"
			onKeyDown={(event) => {
				if (event.key === "Escape") {
					setOpen(false);
					event.currentTarget.querySelector("button")?.focus();
				}
			}}
			onBlur={(event) => {
				if (!event.currentTarget.contains(event.relatedTarget)) {
					setOpen(false);
				}
			}}
		>
			<button
				type="button"
				className={className}
				aria-label={label}
				aria-expanded={open}
				onClick={() => setOpen(!open)}
			>
				{button}
			</button>
			{open && <div className="menu">{children}</div>}
		</div>
	);
}
