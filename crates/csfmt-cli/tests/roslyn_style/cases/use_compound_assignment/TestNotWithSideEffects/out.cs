public class C
{
    int i;

    C Goo() => this;

    void M()
    {
        this.Goo().i = this.Goo().i + 10;
    }
}