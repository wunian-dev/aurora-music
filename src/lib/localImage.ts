import { api } from "@/lib/api";

/** 把本地图片读成 data URL（封面裁切器用） */
export function readImageAsDataUrl(path: string): Promise<string> {
  return api.readImageDataUrl(path);
}
