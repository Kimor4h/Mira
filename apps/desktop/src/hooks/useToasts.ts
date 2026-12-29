import { useCallback, useEffect, useRef, useState } from "react";
import type { ToastItem } from "@/components/motion/ToastStack";

export function useToasts() {
  const [items, setItems] = useState<ToastItem[]>([]);
  const nextId = useRef(1);
  const timersRef = useRef<Map<number, number>>(new Map());

  useEffect(() => {
    const timers = timersRef.current;
    return () => {
      for (const timer of timers.values()) {
        window.clearTimeout(timer);
      }
      timers.clear();
    };
  }, []);

  const dismiss = useCallback((id: number) => {
    const timer = timersRef.current.get(id);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      timersRef.current.delete(id);
    }
    setItems((prev) => prev.filter((item) => item.id !== id));
  }, []);

  const push = useCallback(
    (tone: ToastItem["tone"], title: string, detail?: string) => {
      const id = nextId.current++;
      setItems((prev) => {
        if (prev.length >= 5) {
          for (const evicted of prev.slice(0, prev.length - 4)) {
            const evictedTimer = timersRef.current.get(evicted.id);
            if (evictedTimer !== undefined) {
              window.clearTimeout(evictedTimer);
              timersRef.current.delete(evicted.id);
            }
          }
        }
        return [...prev.slice(-4), { id, tone, title, detail }];
      });
      const timer = window.setTimeout(() => {
        timersRef.current.delete(id);
        setItems((prev) => prev.filter((item) => item.id !== id));
      }, 4200);
      timersRef.current.set(id, timer);
    },
    [],
  );

  return { items, push, dismiss };
}
