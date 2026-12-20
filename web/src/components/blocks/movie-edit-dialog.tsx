import { Controller, useForm } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { z } from "zod";

import { api } from "@/lib/api";
import type { MovieView, QualityProfileView, RootFolderView } from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { invalidateLibrary } from "@/lib/ws";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Form, FormControl, FormItem, FormLabel, FormMessage } from "@/components/ui/form";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

const movieEditSchema = z.object({
  quality_profile_id: z.string().regex(/^\d+$/),
  root_folder_id: z.string().regex(/^\d+$/),
});

type MovieEditValues = z.infer<typeof movieEditSchema>;

function editDefaults(movie: MovieView): MovieEditValues {
  return {
    quality_profile_id: String(movie.quality_profile_id),
    root_folder_id: String(movie.root_folder_id),
  };
}

/** Edit a movie's quality profile and its root folder. */
export function MovieEditDialog({
  open,
  onOpenChange,
  movie,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  movie: MovieView;
}) {
  const queryClient = useQueryClient();
  const form = useForm<MovieEditValues>({
    resolver: zodResolver(movieEditSchema),
    defaultValues: editDefaults(movie),
  });

  const profiles = useQuery({ ...queries.qualityProfiles(), enabled: open });
  const roots = useQuery({ ...queries.rootFolders(), enabled: open });

  const save = useMutation({
    mutationFn: (values: MovieEditValues) =>
      api.updateMovie(movie.id, {
        quality_profile_id: Number(values.quality_profile_id),
        root_folder_id: Number(values.root_folder_id),
      }),
    onSuccess: (updated) => {
      queryClient.setQueryData(queryKeys.movie(movie.id), updated);
      void invalidateLibrary(queryClient, "movies");
      toast.success("Movie updated");
      onOpenChange(false);
    },
  });

  const handleOpenChange = (next: boolean) => {
    if (next) {
      form.reset(editDefaults(movie));
      save.reset();
    }
    onOpenChange(next);
  };

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent data-visual-scope>
        <DialogHeader>
          <DialogTitle>Edit “{movie.title}”</DialogTitle>
          <DialogDescription>The quality profile and the root folder.</DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form
            className="flex flex-col gap-4"
            onSubmit={(event) => {
              // save.mutate shows its own failure in the dialog, so handleSubmit never rejects.
              void form.handleSubmit((values) => save.mutate(values))(event);
            }}
          >
            <Controller
              control={form.control}
              name="quality_profile_id"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>Quality profile</FormLabel>
                  <Select value={field.value} onValueChange={field.onChange}>
                    <FormControl>
                      <SelectTrigger>
                        <SelectValue placeholder="Select a profile" />
                      </SelectTrigger>
                    </FormControl>
                    <SelectContent>
                      {movieOptions(profiles.data, movie.quality_profile_id).map((profile) => (
                        <SelectItem key={profile.id} value={String(profile.id)}>
                          {profile.name}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <FormMessage />
                </FormItem>
              )}
            />
            <Controller
              control={form.control}
              name="root_folder_id"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>Root folder</FormLabel>
                  <Select value={field.value} onValueChange={field.onChange}>
                    <FormControl>
                      <SelectTrigger>
                        <SelectValue placeholder="Select a root folder" />
                      </SelectTrigger>
                    </FormControl>
                    <SelectContent>
                      {rootOptions(roots.data, movie.root_folder_id).map((root) => (
                        <SelectItem key={root.id} value={String(root.id)}>
                          {root.path}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <FormMessage />
                </FormItem>
              )}
            />
            {save.isError ? (
              <RowError error={save.error} fallback="The movie could not be saved." />
            ) : null}
            <DialogFooter>
              <Button
                type="button"
                variant="outline"
                className="max-lg:h-11"
                onClick={() => handleOpenChange(false)}
              >
                Cancel
              </Button>
              <Button type="submit" className="max-lg:h-11" disabled={save.isPending}>
                {save.isPending ? "Saving…" : "Save"}
              </Button>
            </DialogFooter>
          </form>
        </Form>
      </DialogContent>
    </Dialog>
  );
}

// Always including the movie's currently assigned profile even if its list row is missing (a fetch race must not blank the current selection).
function movieOptions(
  profiles: QualityProfileView[] | undefined,
  currentId: number,
): QualityProfileView[] {
  const rows = (profiles ?? []).filter(
    (profile) => profile.media_type === "movies" || profile.id === currentId,
  );
  return rows;
}

function rootOptions(roots: RootFolderView[] | undefined, currentId: number): RootFolderView[] {
  return (roots ?? []).filter((root) => root.media_type === "movies" || root.id === currentId);
}
