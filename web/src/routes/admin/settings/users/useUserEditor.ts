import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { toast } from "sonner";

import { api, type UserView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { usePaneEditor, type EditorTarget } from "@/components/blocks/connection-editor";

const USER_FORM = z
  .object({
    username: z.string().trim().min(1, "Enter a username"),
    password: z.string(),
    role: z.enum(["user", "admin"]),
    // A new account needs a password; an edit keeps the stored one when blank.
    creating: z.boolean(),
  })
  .superRefine((values, ctx) => {
    if (values.creating && values.password === "") {
      ctx.addIssue({ code: "custom", message: "Enter a password", path: ["password"] });
    }
  });

export type UserFormValues = z.input<typeof USER_FORM>;

const USER_RESOLVER = zodResolver(USER_FORM);

function userDefaults(editing: UserView | null): UserFormValues {
  return {
    username: editing?.username ?? "",
    password: "",
    role: editing?.role === "admin" ? "admin" : "user",
    creating: editing === null,
  };
}

type UserTarget = EditorTarget<UserView, "new">;

export function useUserEditor({
  listed,
  idle,
  onClosed,
}: {
  listed?: readonly UserView[];
  idle?: UserTarget;
  onClosed?: () => void;
}) {
  return usePaneEditor<UserFormValues, UserView, "new">({
    resolver: USER_RESOLVER,
    defaults: (target) => userDefaults(target?.stored ?? null),
    guardId: () => "access.users",
    guardLabel: (target) =>
      target?.stored === undefined ? "Add user" : `User ${target.stored.username}`,
    create: async ({ username, password, role }) => {
      const saved = await api.createUser({ username, password, role });
      toast.success(`Created ${saved.username}`);
    },
    update: async ({ username, password, role }, stored) => {
      const saved = await api.updateUser(stored.id, {
        username,
        ...(stored.service_account ? {} : { role }),
        ...(password === "" ? {} : { password }),
      });
      toast.success(`Updated ${saved.username}`);
    },
    listKey: queryKeys.users(),
    saveFailed: (stored) =>
      stored === undefined ? "Could not create the user." : "Could not update the user.",
    listed,
    ...(idle === undefined ? {} : { idle }),
    ...(onClosed === undefined ? {} : { onClosed }),
  });
}

export type UserEditor = ReturnType<typeof useUserEditor>;
