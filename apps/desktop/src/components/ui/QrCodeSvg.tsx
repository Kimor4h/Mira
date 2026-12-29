import { useMemo } from "react";
import type { QrMatrixDto } from "@/types/mira";

interface QrCodeSvgProps {
  qr: QrMatrixDto;
  size?: number;
}

const QUIET_ZONE = 3;

export function QrCodeSvg({ qr, size = 212 }: QrCodeSvgProps) {
  const pathData = useMemo(() => {
    const parts: string[] = [];
    for (let y = 0; y < qr.width; y++) {
      for (let x = 0; x < qr.width; x++) {
        if (qr.modules[y * qr.width + x] === 1) {
          parts.push(`M${x + QUIET_ZONE} ${y + QUIET_ZONE}h1v1h-1z`);
        }
      }
    }
    return parts.join("");
  }, [qr]);

  const total = qr.width + QUIET_ZONE * 2;

  return (
    <div className="inline-flex rounded-2xl border border-slate-200 bg-white p-3 shadow-sm">
      <svg
        width={size}
        height={size}
        viewBox={`0 0 ${total} ${total}`}
        shapeRendering="crispEdges"
        role="img"
        aria-label="小米账号登录二维码"
      >
        <rect width={total} height={total} fill="#ffffff" />
        <path d={pathData} fill="#0f172a" />
      </svg>
    </div>
  );
}
