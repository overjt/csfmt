public class Goo
{
    public void DoThing()
    {
        OrderingSyntax former = orderings[i], latter = orderings[j];
        if ((former, latter) is not (
            {
                Expression: IdentifierNameSyntax
                {
                    Identifier: { ValueText: var formerIdentifier }
                }
            },
            {
                Expression: IdentifierNameSyntax
                {
                    Identifier: { ValueText: var latterIdentifier }
                }
            }))
        {
            continue;
        }
    }
}