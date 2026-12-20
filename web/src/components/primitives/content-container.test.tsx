import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { ContentContainer } from "@/components/primitives/content-container";

describe("ContentContainer", () => {
  it("centres its bands at a readable width on the phone and 1144 px beside the sidebar", () => {
    render(
      <ContentContainer>
        <p>band</p>
      </ContentContainer>,
    );
    const column = screen.getByText("band").parentElement;
    expect(column).toHaveClass("mx-auto", "max-w-3xl", "lg:max-w-286");
  });
});
