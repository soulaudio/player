// The Soul Audio mark. The brand SVG is served from public/ and painted in the
// current text color via a CSS mask, so it inherits the palette (and the active
// theme) without inlining the large source into the bundle. Size and color come
// from the caller's className (e.g. `h-7 w-7 text-primary`).
import { useT } from "../i18n";

interface LogoProps {
  className?: string;
}

const LOGO_URL = `${import.meta.env.BASE_URL}soul-logo.svg`;

export default function Logo({ className }: LogoProps) {
  const { t } = useT();
  return (
    <span
      role="img"
      aria-label={t("brand.name")}
      className={className}
      style={{
        display: "inline-block",
        backgroundColor: "currentColor",
        WebkitMaskImage: `url(${LOGO_URL})`,
        maskImage: `url(${LOGO_URL})`,
        WebkitMaskRepeat: "no-repeat",
        maskRepeat: "no-repeat",
        WebkitMaskPosition: "center",
        maskPosition: "center",
        WebkitMaskSize: "contain",
        maskSize: "contain",
      }}
    />
  );
}
