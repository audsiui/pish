import { useId } from 'react';

export function BrandMark({ size = 32 }: { size?: number }) {
  const gradientId = `pish-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 48 48"
      fill="none"
      role="img"
      aria-label="pish"
    >
      <defs>
        <linearGradient id={gradientId} x1="4" y1="4" x2="44" y2="44" gradientUnits="userSpaceOnUse">
          <stop stopColor="#3b82f6" />
          <stop offset="1" stopColor="#6366f1" />
        </linearGradient>
      </defs>
      <rect x="2" y="2" width="44" height="44" rx="14" fill={`url(#${gradientId})`} />
      <path
        d="M13.5 25.5C17 17.5 25 14 33.5 16c-.8 8.2-6 15-15 17-3.1-1.1-5-4.1-5-7.5Z"
        fill="white"
        fillOpacity="0.95"
      />
      <circle cx="27.2" cy="21.6" r="1.8" fill="#3b82f6" />
      <path
        d="M14 27.2c2 4 5 6.7 9.6 7.8"
        stroke="white"
        strokeOpacity="0.55"
        strokeWidth="2"
        strokeLinecap="round"
      />
    </svg>
  );
}
