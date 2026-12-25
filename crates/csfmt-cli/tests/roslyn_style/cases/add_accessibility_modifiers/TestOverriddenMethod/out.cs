public abstract class TestClass
{
    public abstract string Test { get; }
}

public class Derived : TestClass
{
    public override string Test { get; }
}