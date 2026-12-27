/** The drawings' line icons, by name. */
const PATHS = {
	chevron: <path d="M6 9l6 6 6-6" />,
	search: (
		<>
			<circle cx="11" cy="11" r="7" />
			<path d="M20 20l-4-4" />
		</>
	),
	external: (
		<path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" />
	),
	code: <path d="M8 7l-5 5 5 5M16 7l5 5-5 5" />,
	download: <path d="M12 4v11M7 11l5 5 5-5M5 20h14" />,
	repo: (
		<path d="M5 4.500A1.500 1.500 0 0 1 6.500 3H19v18H6.500A1.500 1.500 0 0 1 5 19.500zM5 17.500A1.500 1.500 0 0 1 6.500 16H19" />
	),
	folder: (
		<path d="M3.500 7a2 2 0 0 1 2-2h4l2 2.500h7a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z" />
	),
	history: (
		<path d="M4 12a8 8 0 1 0 2.500-5.800L4 8.500M4 4v4.500h4.500M12 8v4.500l3 2" />
	),
	changes: (
		<>
			<circle cx="6" cy="6" r="2.200" />
			<circle cx="6" cy="18" r="2.200" />
			<circle cx="18" cy="18" r="2.200" />
			<path d="M6 8.200v7.600M11 6h4a3 3 0 0 1 3 3v6.800M13.500 3.500L11 6l2.500 2.500" />
		</>
	),
	back: <path d="M9 7L4 12l5 5M4 12h11a5 5 0 0 1 0 10h-2" />,
	chevronRight: <path d="M9 6l6 6-6 6" />,
	copy: <path d="M9 9h11v11H9zM5 15H4V4h11v1" />,
	plus: <path d="M12 5v14M5 12h14" />,
	dots: (
		<>
			<circle cx="5" cy="12" r="1" />
			<circle cx="12" cy="12" r="1" />
			<circle cx="19" cy="12" r="1" />
		</>
	),
	settings: (
		<>
			<circle cx="12" cy="12" r="3" />
			<path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.600 5.600l2.100 2.100M16.300 16.300l2.100 2.100M5.600 18.400l2.100-2.100M16.300 7.700l2.100-2.100" />
		</>
	),
	key: (
		<>
			<circle cx="8" cy="15" r="4" />
			<path d="M11 12l8-8M16 7l3 3" />
		</>
	),
	computer: (
		<>
			<rect x="3" y="5" width="18" height="12" rx="2" />
			<path d="M9 21h6M12 17v4" />
		</>
	),
	check: <path d="M5 12l5 5 9-10" />,
	file: <path d="M6 3h8l4 4v14H6zM14 3v4h4" />,
	book: (
		<path d="M12 6c-2-1.500-5-2-8-2v14c3 0 6 .5 8 2 2-1.500 5-2 8-2V4c-3 0-6 .5-8 2zM12 6v14" />
	),
	lock: (
		<>
			<rect x="5" y="11" width="14" height="9" rx="2" />
			<path d="M8 11V8a4 4 0 0 1 8 0v3" />
		</>
	),
	globe: (
		<>
			<circle cx="12" cy="12" r="8" />
			<path d="M4 12h16M12 4c3 3 3 13 0 16M12 4c-3 3-3 13 0 16" />
		</>
	),
	tag: (
		<>
			<path d="M4 4h8l8 8-8 8-8-8z" />
			<circle cx="8.500" cy="8.500" r="1" />
		</>
	),
};

/** One of the drawings' icons, `size` pixels a side. It is decoration. */
export function Icon({
	name,
	size,
}: {
	name: keyof typeof PATHS;
	size: number;
}) {
	return (
		<svg
			className="icon"
			width={size}
			height={size}
			viewBox="0 0 24 24"
			fill="none"
			stroke="currentColor"
			strokeWidth="1.7"
			strokeLinecap="round"
			strokeLinejoin="round"
			aria-hidden="true"
		>
			{PATHS[name]}
		</svg>
	);
}
