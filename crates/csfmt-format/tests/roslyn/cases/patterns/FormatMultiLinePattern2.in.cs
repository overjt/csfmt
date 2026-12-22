class TypeName
{
    private static bool IsCallingConventionModifier(CustomModifier modifier)
    {
        var modifierType = ((CSharpCustomModifier)modifier).ModifierSymbol;
        return (object)modifierType.ContainingAssembly == modifierType.ContainingAssembly.CorLibrary
               && modifierType.Name != "CallConv"
               && modifierType.Arity == 0
               && modifierType.Name.StartsWith("CallConv", StringComparison.Ordinal)
               && modifierType.ContainingNamespace is
                  {
                      Name: "CompilerServices",
                      ContainingNamespace:
                      {
                          Name: "Runtime",
                          ContainingNamespace:
                          {
                              Name: "System",
                              ContainingNamespace: { IsGlobalNamespace: true }
                          }
                      }
                  };
    }
}