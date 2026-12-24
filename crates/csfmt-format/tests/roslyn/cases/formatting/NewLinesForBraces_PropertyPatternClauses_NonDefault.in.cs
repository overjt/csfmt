
class A
{
    public string Name { get; }

    public bool IsFoo(A a)
    {
        return a is
        {
            Name: "foo",
        };
    }
}