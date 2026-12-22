
class A
{
    public string Name { get; }

    public bool IsFoo(A a)
    {
        return a switch
        {
            { Name: "foo" } => true,
            _ => false,
        };
    }
}