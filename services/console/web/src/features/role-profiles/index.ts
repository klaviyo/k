import { UsersRound } from "lucide-react";

import type { FeatureModule } from "@/app/types";

const roleProfiles: FeatureModule = {
  id: "role-profiles",
  routes: [
    {
      path: "/console/my-roles",
      lazy: () => import("./pages/RoleProfilesList").then((m) => ({ Component: m.default })),
    },
    {
      path: "/console/my-roles/new",
      lazy: () => import("./pages/RoleProfileNew").then((m) => ({ Component: m.default })),
    },
    {
      path: "/console/my-roles/:id/skills/new",
      lazy: () => import("./pages/RoleSkillNew").then((m) => ({ Component: m.default })),
    },
    {
      path: "/console/my-roles/:id/skills/:skillId/edit",
      lazy: () => import("./pages/RoleSkillEdit").then((m) => ({ Component: m.default })),
    },
    {
      path: "/console/my-roles/:id/skills/:skillId",
      lazy: () => import("./pages/RoleSkillView").then((m) => ({ Component: m.default })),
    },
    {
      path: "/console/my-roles/:id",
      lazy: () => import("./pages/RoleProfileDetail").then((m) => ({ Component: m.default })),
    },
  ],
  nav: [
    {
      id: "role-profiles",
      label: "Roles",
      to: "/console/my-roles",
      icon: UsersRound,
      placement: "group",
      order: 36,
      visible: (me) => me.nav.teams,
    },
  ],
};

export default roleProfiles;
