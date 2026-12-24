import { useNavigate } from "react-router";
import { toast } from "sonner";

import { DOWNLOADS_PATH } from "@/lib/pages";

/** Raises the notice of a download that started, whose Show opens Downloads. */
export function useDownloadsNotice(): (text: string) => void {
  const navigate = useNavigate();
  return (text) =>
    toast.success(text, {
      action: { label: "Show", onClick: () => void navigate(DOWNLOADS_PATH) },
    });
}
